// Baseline JPEG encoder (own code): YCbCr 4:2:0, standard Huffman tables, quality scaling as in the IJG library.
// Used for the thumbnail cache now and for converting pictures later.
use super::Image;

const ZIG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];
const QL: [u32; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109,
    103, 77, 24, 35, 55, 64, 81, 104, 113, 92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];
const QC: [u32; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99, 47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];
// standard Huffman tables (JPEG spec. annex K)
const DC_L_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_C_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_L_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const AC_C_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const AC_L_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42,
    0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35,
    0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67,
    0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98,
    0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7,
    0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4,
    0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];
const AC_C_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1,
    0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a,
    0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66,
    0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96,
    0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4,
    0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];

/// (code, length) for every symbol.
fn codes(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); 256] {
    let mut t = [(0u16, 0u8); 256];
    let (mut code, mut k) = (0u16, 0usize);
    for (l, &n) in bits.iter().enumerate() {
        for _ in 0..n {
            t[vals[k] as usize] = (code, l as u8 + 1);
            code += 1;
            k += 1;
        }
        code <<= 1;
    }
    t
}

struct Out {
    v: Vec<u8>,
    acc: u32,
    n: u32,
}
impl Out {
    fn put(&mut self, code: u32, len: u32) {
        self.acc = (self.acc << len) | (code & ((1 << len) - 1));
        self.n += len;
        while self.n >= 8 {
            let b = (self.acc >> (self.n - 8)) as u8;
            self.v.push(b);
            if b == 0xFF {
                self.v.push(0);
            }
            self.n -= 8;
        }
    }
    fn flush(&mut self) {
        if self.n > 0 {
            let pad = 8 - self.n;
            self.put((1 << pad) - 1, pad);
        }
    }
}

fn fdct(b: &mut [f32; 64]) {
    // separable float DCT-II, good enough for an encoder; the cosines (with their scale) are worked out once
    static K: std::sync::OnceLock<[[f32; 8]; 8]> = std::sync::OnceLock::new();
    let k = K.get_or_init(|| {
        std::array::from_fn(|x| {
            std::array::from_fn(|u| {
                let c = if u == 0 { std::f32::consts::FRAC_1_SQRT_2 } else { 1.0 };
                (((2 * x + 1) * u) as f32 * std::f32::consts::PI / 16.0).cos() * c / 2.0
            })
        })
    });
    let mut t = [0f32; 64];
    for y in 0..8 {
        for u in 0..8 {
            t[y * 8 + u] = (0..8).map(|x| b[y * 8 + x] * k[x][u]).sum::<f32>();
        }
    }
    for x in 0..8 {
        for v in 0..8 {
            b[v * 8 + x] = (0..8).map(|y| t[y * 8 + x] * k[y][v]).sum::<f32>();
        }
    }
}

fn qtable(base: &[u32; 64], q: u32) -> [u16; 64] {
    let q = q.clamp(1, 100);
    let s = if q < 50 { 5000 / q } else { 200 - 2 * q };
    std::array::from_fn(|i| ((base[i] * s + 50) / 100).clamp(1, 255) as u16)
}

fn seg(v: &mut Vec<u8>, m: u8, body: &[u8]) {
    v.extend_from_slice(&[0xFF, m]);
    v.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    v.extend_from_slice(body);
}

/// Encodes RGBA (alpha is dropped, composited on `bg`) as a baseline JPEG.
#[allow(dead_code)]
pub fn encode(img: &Image, quality: u32, bg: [u8; 3]) -> Vec<u8> {
    encode_with_comment(img, quality, bg, None)
}

/// As `encode`, with a COM segment (e.g. the source path of a cached thumbnail).
pub fn encode_with_comment(img: &Image, quality: u32, bg: [u8; 3], comment: Option<&str>) -> Vec<u8> {
    encode_opts(img, &Opts { quality, bg, sub444: false, optimize: false }, comment)
}

pub struct Opts {
    pub quality: u32,
    pub bg: [u8; 3],
    /// full colour resolution (4:4:4) instead of half in both directions (4:2:0)
    pub sub444: bool,
    /// Huffman tables made for this picture (smaller file) instead of the standard ones
    pub optimize: bool,
}

/// A quantized block in zigzag order.
type Block = [i16; 64];

fn quantize(b: &mut [f32; 64], q: &[u16; 64]) -> Block {
    for v in b.iter_mut() {
        *v -= 128.0;
    }
    fdct(b);
    let mut out = [0i16; 64];
    for (k, &z) in ZIG.iter().enumerate() {
        out[k] = (b[z] / q[z] as f32).round().clamp(-2047.0, 2047.0) as i16;
    }
    out
}

fn category(v: i32) -> u32 {
    32 - v.unsigned_abs().leading_zeros()
}

/// Symbols of one block: calls `f(table, symbol)` (table 0 DC, 1 AC) and also gives the extra bits.
fn symbols(b: &Block, pred: &mut i32, mut f: impl FnMut(usize, u8, u32, u32)) {
    let enc = |v: i32| -> (u32, u32) {
        let n = category(v);
        (if v < 0 { (v - 1) as u32 & ((1 << n) - 1) } else { v as u32 }, n)
    };
    let d = b[0] as i32 - *pred;
    *pred = b[0] as i32;
    let (bits, n) = enc(d);
    f(0, n as u8, bits, n);
    let mut run = 0;
    for &v in &b[1..] {
        if v == 0 {
            run += 1;
            continue;
        }
        while run > 15 {
            f(1, 0xF0, 0, 0);
            run -= 16;
        }
        let (bits, n) = enc(v as i32);
        f(1, (run << 4 | n) as u8, bits, n);
        run = 0;
    }
    if run > 0 {
        f(1, 0, 0, 0);
    }
}

/// Optimal Huffman table (lengths at most 16, the all-ones code kept free) as BITS and values.
fn optimal(freq: &[u32; 256]) -> ([u8; 16], Vec<u8>) {
    let mut f: Vec<u32> = freq.to_vec();
    f.push(1); // a dummy symbol: removing it afterwards frees the all-ones code
    let len = super::encode::code_lengths(&f, 16);
    let mut bits = [0u8; 16];
    let mut vals: Vec<(u8, u8)> = Vec::new();
    for (s, &l) in len.iter().enumerate().take(256) {
        if l > 0 {
            bits[l as usize - 1] += 1;
            vals.push((l, s as u8));
        }
    }
    vals.sort();
    (bits, vals.into_iter().map(|v| v.1).collect())
}

pub fn encode_opts(img: &Image, o: &Opts, comment: Option<&str>) -> Vec<u8> {
    let mut v = Vec::new();
    encode_stream(&mut super::stream::ImageRows::raw(img), o, comment, &[], &mut v).unwrap();
    v
}

/// JPEG of the rows of `src`, written to `wr`; `meta`: segments put after the JFIF one (EXIF, ICC).
/// A big picture goes stripe by stripe; with optimized tables it is read twice (counted, then written).
pub fn encode_stream(src: &mut dyn super::stream::RowSource, o: &Opts, comment: Option<&str>, meta: &[u8], wr: &mut dyn std::io::Write) -> std::io::Result<()> {
    let (w, h) = (src.width(), src.height());
    let ql = qtable(&QL, o.quality);
    let qc = qtable(&QC, o.quality);
    let bg = o.bg;
    let mcu = if o.sub444 { 8 } else { 16 };
    let (mw, mh) = (w.div_ceil(mcu), h.div_ceil(mcu));
    let per_mcu = if o.sub444 { 3 } else { 6 };
    // colour conversion (edge pixels repeated); `buf` holds the rows of the stripe from `y0` on
    let px = |buf: &[u8], y0: usize, x: usize, y: usize| -> [f32; 3] {
        let o = ((y.min(h - 1) - y0) * w + x.min(w - 1)) * 4;
        let p = &buf[o..o + 4];
        let a = p[3] as f32 / 255.0;
        let c = |i: usize| p[i] as f32 * a + bg[i] as f32 * (1.0 - a);
        let (r, g, b) = (c(0), c(1), c(2));
        [0.299 * r + 0.587 * g + 0.114 * b, -0.168736 * r - 0.331264 * g + 0.5 * b + 128.0, 0.5 * r - 0.418688 * g - 0.081312 * b + 128.0]
    };
    // 1: the blocks of every MCU, in stripes of MCU rows (on all cores); a big picture is done stripe by
    // stripe (about 64 MB of blocks each), so its blocks are never all in memory at once
    let row_blocks = mw * per_mcu;
    let stripe = (64usize << 20).div_ceil(row_blocks * std::mem::size_of::<Block>()).max(1).min(mh);
    let threads = super::threads_for(w * h, 16);
    // the rows of the stripe from MCU row `first` on (a source that ends early: empty rows)
    let fill = |src: &mut dyn super::stream::RowSource, first: usize, buf: &mut Vec<u8>| {
        let (y0, y1) = (first * mcu, ((first + stripe) * mcu).min(h));
        buf.clear();
        super::stream::read_rows(src, buf, y1 - y0);
    };
    let quantize_rows = |first: usize, buf: &[u8], blocks: &mut Vec<Block>| {
        let rows = stripe.min(mh - first);
        let y0 = first * mcu;
        blocks.clear();
        blocks.resize(rows * row_blocks, [0; 64]);
        let rows_per = rows.div_ceil(threads).max(1);
        super::par_chunks(blocks, rows_per * row_blocks, |k, chunk| {
            for (r, row) in chunk.chunks_mut(row_blocks).enumerate() {
                let my = (first + k * rows_per + r) * mcu;
                for (mx_i, out) in row.chunks_mut(per_mcu).enumerate() {
                    let mx = mx_i * mcu;
                    if o.sub444 {
                        let mut c = [[0f32; 64]; 3];
                        for j in 0..8 {
                            for i in 0..8 {
                                let p = px(buf, y0, mx + i, my + j);
                                for (ch, v) in p.iter().enumerate() {
                                    c[ch][j * 8 + i] = *v;
                                }
                            }
                        }
                        out[0] = quantize(&mut c[0], &ql);
                        out[1] = quantize(&mut c[1], &qc);
                        out[2] = quantize(&mut c[2], &qc);
                    } else {
                        let mut cb = [0f32; 64];
                        let mut cr = [0f32; 64];
                        for by in 0..2 {
                            for bx in 0..2 {
                                let mut y = [0f32; 64];
                                for j in 0..8 {
                                    for i in 0..8 {
                                        let p = px(buf, y0, mx + bx * 8 + i, my + by * 8 + j);
                                        y[j * 8 + i] = p[0];
                                        let kk = (by * 4 + j / 2) * 8 + bx * 4 + i / 2;
                                        cb[kk] += p[1] / 4.0;
                                        cr[kk] += p[2] / 4.0;
                                    }
                                }
                                out[by * 2 + bx] = quantize(&mut y, &ql);
                            }
                        }
                        out[4] = quantize(&mut cb, &qc);
                        out[5] = quantize(&mut cr, &qc);
                    }
                }
            }
        });
    };
    let mut blocks: Vec<Block> = Vec::new();
    let mut buf: Vec<u8> = Vec::new();
    let comp = |k: usize| -> usize { if k < per_mcu - 2 { 0 } else { k - (per_mcu - 3) } }; // 0 Y, 1 Cb, 2 Cr
    // 2: the Huffman tables (standard, or counted from this picture: a big one is quantized twice)
    let (tables, dht): ([[(u16, u8); 256]; 4], Vec<(u8, [u8; 16], Vec<u8>)>) = if o.optimize {
        let mut freq = [[0u32; 256]; 4]; // DC luma, AC luma, DC chroma, AC chroma
        let mut pred = [0i32; 3];
        for first in (0..mh).step_by(stripe) {
            fill(src, first, &mut buf);
            quantize_rows(first, &buf, &mut blocks);
            for (k, b) in blocks.iter().enumerate() {
                let c = comp(k % per_mcu);
                let t = if c == 0 { 0 } else { 2 };
                symbols(b, &mut pred[c], |tab, sym, _, _| freq[t + tab][sym as usize] += 1);
            }
        }
        let mut dht = Vec::new();
        let mut tables = [[(0u16, 0u8); 256]; 4];
        for (i, cls) in [0x00u8, 0x10, 0x01, 0x11].iter().enumerate() {
            let (bits, vals) = optimal(&freq[i]);
            tables[i] = codes(&bits, &vals);
            dht.push((*cls, bits, vals));
        }
        if stripe < mh {
            src.restart();
        }
        (tables, dht)
    } else {
        (
            [codes(&DC_L_BITS, &DC_VALS), codes(&AC_L_BITS, &AC_L_VALS), codes(&DC_C_BITS, &DC_VALS), codes(&AC_C_BITS, &AC_C_VALS)],
            vec![(0x00, DC_L_BITS, DC_VALS.to_vec()), (0x10, AC_L_BITS, AC_L_VALS.to_vec()), (0x01, DC_C_BITS, DC_VALS.to_vec()), (0x11, AC_C_BITS, AC_C_VALS.to_vec())],
        )
    };
    // 3: the file
    let mut out = vec![0xFF, 0xD8];
    seg(&mut out, 0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    out.extend_from_slice(meta);
    if let Some(c) = comment {
        let b = c.as_bytes();
        seg(&mut out, 0xFE, &b[..b.len().min(65000)]);
    }
    for (id, q) in [(0u8, &ql), (1, &qc)] {
        let mut b = vec![id];
        b.extend(ZIG.iter().map(|&z| q[z] as u8));
        seg(&mut out, 0xDB, &b);
    }
    let mut sof = vec![8, (h >> 8) as u8, h as u8, (w >> 8) as u8, w as u8, 3];
    sof.extend_from_slice(&[1, if o.sub444 { 0x11 } else { 0x22 }, 0, 2, 0x11, 1, 3, 0x11, 1]);
    seg(&mut out, 0xC0, &sof);
    for (cls, bits, vals) in &dht {
        let mut b = vec![*cls];
        b.extend_from_slice(bits);
        b.extend_from_slice(vals);
        seg(&mut out, 0xC4, &b);
    }
    seg(&mut out, 0xDA, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);
    let mut ow = Out { v: out, acc: 0, n: 0 };
    let mut pred = [0i32; 3];
    for first in (0..mh).step_by(stripe) {
        // one stripe already in hand (a picture of a single stripe after counting) is not done again
        if !(o.optimize && stripe >= mh) {
            fill(src, first, &mut buf);
            quantize_rows(first, &buf, &mut blocks);
        }
        for (k, b) in blocks.iter().enumerate() {
            let c = comp(k % per_mcu);
            let t = if c == 0 { 0 } else { 2 };
            symbols(b, &mut pred[c], |tab, sym, bits, n| {
                let code = tables[t + tab][sym as usize];
                ow.put(code.0 as u32, code.1 as u32);
                if n > 0 {
                    ow.put(bits, n);
                }
            });
        }
        // what is done goes out (the bits of an unfinished byte stay)
        wr.write_all(&ow.v)?;
        ow.v.clear();
    }
    ow.flush();
    ow.v.extend_from_slice(&[0xFF, 0xD9]);
    wr.write_all(&ow.v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_round_trip() {
        let (w, h) = (75u32, 49u32);
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                img.rgba[o..o + 4].copy_from_slice(&[(x * 3) as u8, (y * 5) as u8, if (x / 4 + y / 4) % 2 == 0 { 230 } else { 20 }, 255]);
            }
        }
        let mut sizes = Vec::new();
        for (sub444, optimize) in [(false, false), (false, true), (true, false), (true, true)] {
            let d = encode_opts(&img, &Opts { quality: 90, bg: [255; 3], sub444, optimize }, None);
            let back = super::super::jpeg::decode(&d).unwrap();
            let err: f64 = img.rgba.iter().zip(&back.rgba).map(|(a, b)| (*a as f64 - *b as f64).abs()).sum::<f64>() / img.rgba.len() as f64;
            assert!(err < 20.0, "444 {} opt {} err {}", sub444, optimize, err);
            sizes.push((sub444, optimize, d.len(), err));
        }
        println!("{:?}", sizes);
        // optimized tables are smaller; 4:4:4 keeps the colour edges better
        assert!(sizes[1].2 < sizes[0].2 && sizes[3].2 < sizes[2].2);
        assert!(sizes[2].3 < sizes[0].3);
    }

    /// JPEG_FILE=x JPEG_OUT=dir: a photo with every option (size, time)
    #[test]
    #[ignore]
    fn photo_options() {
        let f = std::env::var("JPEG_FILE").unwrap();
        let ext = std::path::Path::new(&f).extension().unwrap().to_string_lossy().to_lowercase();
        let img = super::super::decode(&std::fs::read(&f).unwrap(), &ext).ok().unwrap().image;
        let dir = std::env::var("JPEG_OUT").unwrap();
        for (sub444, optimize) in [(false, false), (false, true), (true, true)] {
            let t = std::time::Instant::now();
            let d = encode_opts(&img, &Opts { quality: 90, bg: [255; 3], sub444, optimize }, None);
            println!("{}x{} 444 {} optimize {}: {} bytes in {:?}", img.w, img.h, sub444, optimize, d.len(), t.elapsed());
            std::fs::write(format!("{}/j_{}_{}.jpg", dir, sub444, optimize), d).unwrap();
        }
    }

    #[test]
    #[ignore]
    fn roundtrip() {
        let f = std::env::var("ENC_IN").unwrap();
        let d = std::fs::read(&f).unwrap();
        let p = super::super::decode(&d, "png").unwrap();
        let t = std::time::Instant::now();
        let j = super::encode(&p.image, 85, [255, 255, 255]);
        println!("encoded {} bytes in {:?}", j.len(), t.elapsed());
        std::fs::write(std::env::var("ENC_OUT").unwrap(), &j).unwrap();
        let back = super::super::jpeg::decode(&j).unwrap();
        let dc = super::super::jpeg::decode_opts(&j, true).unwrap();
        println!("own decode {}x{}, dc-only {}x{}", back.w, back.h, dc.w, dc.h);
    }
}
