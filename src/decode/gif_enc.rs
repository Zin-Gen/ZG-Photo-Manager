// GIF writer (own code): a palette of up to 256 colours (median cut, refined by k-means), dithering
// (Floyd–Steinberg or ordered), transparency and LZW compression.
#[cfg(test)]
use super::Image;

#[derive(Clone, Copy, PartialEq)]
pub enum Dither {
    None,
    FloydSteinberg,
    Ordered,
}

/// The colours of the opaque pixels, gathered row by row: a histogram of 5-bit colours (quick for large
/// pictures) and, while there are few, the exact colours.
struct Colours {
    n: usize,
    hist: std::collections::HashMap<u16, (u64, [u64; 3])>,
    exact: Vec<[u8; 3]>,
    seen: std::collections::HashSet<[u8; 3]>,
}

impl Colours {
    fn new(n: usize) -> Self {
        Colours { n, hist: Default::default(), exact: Vec::new(), seen: Default::default() }
    }
    fn add(&mut self, rgba: &[u8]) {
        for p in rgba.chunks_exact(4).filter(|p| p[3] >= 128) {
            let k = ((p[0] as u16 >> 3) << 10) | ((p[1] as u16 >> 3) << 5) | (p[2] as u16 >> 3);
            let e = self.hist.entry(k).or_insert((0, [0; 3]));
            e.0 += 1;
            for c in 0..3 {
                e.1[c] += p[c] as u64;
            }
            if self.exact.len() <= self.n && self.seen.insert([p[0], p[1], p[2]]) {
                self.exact.push([p[0], p[1], p[2]]);
            }
        }
    }
}

/// Up to `n` colours for the opaque pixels; true when they are all the colours of the picture.
fn palette(cols: Colours) -> (Vec<[u8; 3]>, bool) {
    let n = cols.n;
    let (hist, exact) = (cols.hist, cols.exact);
    // few colours: all of them exactly
    if exact.len() <= n {
        return (if exact.is_empty() { vec![[0, 0, 0]] } else { exact }, true);
    }
    // (count, mean colour) of each histogram cell
    // in the order of the colours (a HashMap has none: the palette would change from run to run)
    let mut hist: Vec<(u16, (u64, [u64; 3]))> = hist.into_iter().collect();
    hist.sort_unstable_by_key(|e| e.0);
    let cells: Vec<(u64, [f32; 3])> = hist.iter().map(|(_, v)| v).map(|(c, s)| (*c, std::array::from_fn(|k| (s[k] as f64 / *c as f64) as f32))).collect();
    // median cut: split the box with the widest weighted range at its median
    let mut boxes: Vec<Vec<usize>> = vec![(0..cells.len()).collect()];
    while boxes.len() < n {
        let mut best = None;
        for (bi, b) in boxes.iter().enumerate() {
            if b.len() < 2 {
                continue;
            }
            for c in 0..3 {
                let (lo, hi) = b.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &i| (lo.min(cells[i].1[c]), hi.max(cells[i].1[c])));
                let w: u64 = b.iter().map(|&i| cells[i].0).sum();
                let score = (hi - lo) * (w as f32).sqrt();
                if best.map(|(s, _, _)| score > s).unwrap_or(true) {
                    best = Some((score, bi, c));
                }
            }
        }
        let Some((_, bi, c)) = best else { break };
        let mut b = boxes.swap_remove(bi);
        b.sort_by(|&x, &y| cells[x].1[c].total_cmp(&cells[y].1[c]));
        let total: u64 = b.iter().map(|&i| cells[i].0).sum();
        let mut acc = 0;
        let mut cut = 1;
        for (k, &i) in b.iter().enumerate() {
            acc += cells[i].0;
            if acc * 2 >= total {
                cut = (k + 1).clamp(1, b.len() - 1);
                break;
            }
        }
        let rest = b.split_off(cut);
        boxes.push(b);
        boxes.push(rest);
    }
    let mut pal: Vec<[f32; 3]> = boxes
        .iter()
        .map(|b| {
            let w: f32 = b.iter().map(|&i| cells[i].0 as f32).sum();
            std::array::from_fn(|c| b.iter().map(|&i| cells[i].1[c] * cells[i].0 as f32).sum::<f32>() / w.max(1.0))
        })
        .collect();
    // k-means on the cells: every colour moves to the mean of what it stands for
    for _ in 0..6 {
        let mut sum = vec![[0f64; 4]; pal.len()];
        for (cnt, col) in &cells {
            let k = nearest_f(&pal, col);
            for c in 0..3 {
                sum[k][c] += col[c] as f64 * *cnt as f64;
            }
            sum[k][3] += *cnt as f64;
        }
        for (p, s) in pal.iter_mut().zip(&sum) {
            if s[3] > 0.0 {
                *p = std::array::from_fn(|c| (s[c] / s[3]) as f32);
            }
        }
    }
    (pal.iter().map(|p| p.map(|v| v.round().clamp(0.0, 255.0) as u8)).collect(), false)
}

fn nearest_f(pal: &[[f32; 3]], c: &[f32; 3]) -> usize {
    let mut best = (0, f32::MAX);
    for (k, p) in pal.iter().enumerate() {
        // weighted like the eye: green counts most
        let d = 2.0 * (p[0] - c[0]).powi(2) + 4.0 * (p[1] - c[1]).powi(2) + 3.0 * (p[2] - c[2]).powi(2);
        if d < best.1 {
            best = (k, d);
        }
    }
    best.0
}

/// Nearest palette entry for 6-bit-per-channel colours, worked out on first use.
struct Lookup<'a> {
    pal: &'a [[u8; 3]],
    palf: Vec<[f32; 3]>,
    cache: Vec<u16>,
}

impl<'a> Lookup<'a> {
    fn new(pal: &'a [[u8; 3]]) -> Self {
        Lookup { pal, palf: pal.iter().map(|p| p.map(|v| v as f32)).collect(), cache: vec![u16::MAX; 1 << 18] }
    }
    fn get(&mut self, c: [f32; 3]) -> usize {
        let q = |v: f32| (v.clamp(0.0, 255.0) as usize) >> 2;
        let key = q(c[0]) << 12 | q(c[1]) << 6 | q(c[2]);
        if self.cache[key] == u16::MAX {
            // the centre of the 6-bit cell
            let cc = [(q(c[0]) << 2) as f32 + 1.5, (q(c[1]) << 2) as f32 + 1.5, (q(c[2]) << 2) as f32 + 1.5];
            self.cache[key] = nearest_f(&self.palf, &cc) as u16;
        }
        self.cache[key] as usize
    }
}

const BAYER: [[f32; 4]; 4] = [[0.0, 8.0, 2.0, 10.0], [12.0, 4.0, 14.0, 6.0], [3.0, 11.0, 1.0, 9.0], [15.0, 7.0, 13.0, 5.0]];

/// Palette indices row by row; `transparent`: the index of transparent pixels. The error carried to the
/// next pixels (Floyd–Steinberg) goes on from row to row.
struct Indexer<'a> {
    lk: Lookup<'a>,
    full: usize,
    dither: Dither,
    transparent: Option<usize>,
    y: usize,
    err_cur: Vec<[f32; 3]>,
    err_next: Vec<[f32; 3]>,
}

impl<'a> Indexer<'a> {
    fn new(pal: &'a [[u8; 3]], w: usize, dither: Dither, transparent: Option<usize>) -> Self {
        // the transparent entry is never chosen for a visible pixel
        let lk = Lookup::new(&pal[..pal.len() - transparent.is_some() as usize]);
        Indexer { lk, full: pal.len(), dither, transparent, y: 0, err_cur: vec![[0f32; 3]; w + 2], err_next: vec![[0f32; 3]; w + 2] }
    }

    fn row(&mut self, px: &[u8], out: &mut [u8]) {
        let w = out.len();
        let (y, dither) = (self.y, self.dither);
        // serpentine: every other row right to left (fewer streaks)
        let rev = dither == Dither::FloydSteinberg && y % 2 == 1;
        for xi in 0..w {
            let x = if rev { w - 1 - xi } else { xi };
            let p = &px[x * 4..x * 4 + 4];
            if p[3] < 128 {
                if let Some(t) = self.transparent {
                    out[x] = t as u8;
                    continue;
                }
            }
            let mut c = [p[0] as f32, p[1] as f32, p[2] as f32];
            match dither {
                Dither::FloydSteinberg => {
                    for k in 0..3 {
                        c[k] += self.err_cur[x + 1][k];
                    }
                }
                Dither::Ordered => {
                    // the spread follows how far apart the colours are
                    let s = (255.0 / (self.full as f32).cbrt() * 0.5).min(48.0);
                    let t = (BAYER[y % 4][x % 4] + 0.5) / 16.0 - 0.5;
                    for v in c.iter_mut() {
                        *v += t * s;
                    }
                }
                Dither::None => {}
            }
            let k = self.lk.get(c);
            out[x] = k as u8;
            if dither == Dither::FloydSteinberg {
                let e: [f32; 3] = std::array::from_fn(|i| (c[i] - self.lk.pal[k][i] as f32).clamp(-96.0, 96.0));
                let (ahead, back) = if rev { (x, x + 2) } else { (x + 2, x) };
                for i in 0..3 {
                    self.err_cur[ahead][i] += e[i] * 7.0 / 16.0;
                    self.err_next[back][i] += e[i] * 3.0 / 16.0;
                    self.err_next[x + 1][i] += e[i] * 5.0 / 16.0;
                    self.err_next[ahead][i] += e[i] * 1.0 / 16.0;
                }
            }
        }
        std::mem::swap(&mut self.err_cur, &mut self.err_next);
        self.err_next.iter_mut().for_each(|e| *e = [0.0; 3]);
        self.y += 1;
    }
}

/// LZW of the indices, made as they come: whole bytes are taken from `out` as they are done.
struct Lzw {
    out: Vec<u8>,
    acc: u64,
    nbits: u32,
    /// dictionary: (prefix code, next byte) → code
    dict: Vec<u16>,
    next: u32,
    size: u32,
    min: u32,
    cur: Option<u32>,
}

impl Lzw {
    fn new(min: u32) -> Self {
        let mut z = Lzw { out: Vec::new(), acc: 0, nbits: 0, dict: vec![0u16; 4096 * 256], next: (1 << min) + 2, size: min + 1, min, cur: None };
        z.put(1 << min, min + 1);
        z
    }
    fn put(&mut self, code: u32, size: u32) {
        self.acc |= (code as u64) << self.nbits;
        self.nbits += size;
        while self.nbits >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.nbits -= 8;
        }
    }
    fn push(&mut self, data: &[u8]) {
        let (clear, eoi) = (1u32 << self.min, (1u32 << self.min) + 1);
        for &b in data {
            let Some(p) = self.cur else {
                self.cur = Some(b as u32);
                continue;
            };
            let k = p as usize * 256 + b as usize;
            if self.dict[k] != 0 {
                self.cur = Some(self.dict[k] as u32);
                continue;
            }
            self.put(p, self.size);
            if self.next < 4096 {
                self.dict[k] = self.next as u16;
                self.next += 1;
                if self.next > (1 << self.size) && self.size < 12 {
                    self.size += 1;
                }
            } else {
                // the table is full: start again
                self.put(clear, self.size);
                self.dict.iter_mut().for_each(|v| *v = 0);
                self.next = eoi + 1;
                self.size = self.min + 1;
            }
            self.cur = Some(b as u32);
        }
    }
    fn finish(&mut self) {
        if let Some(p) = self.cur.take() {
            self.put(p, self.size);
        }
        self.put((1 << self.min) + 1, self.size);
        if self.nbits > 0 {
            self.out.push(self.acc as u8);
            self.nbits = 0;
        }
    }
    /// The finished data in sub-blocks of 255 bytes (all of it when `all`).
    fn blocks(&mut self, all: bool, wr: &mut dyn std::io::Write) -> std::io::Result<()> {
        let n = if all { self.out.len() } else { self.out.len() / 255 * 255 };
        let mut b = Vec::with_capacity(n + n / 255 + 1);
        for part in self.out[..n].chunks(255) {
            b.push(part.len() as u8);
            b.extend_from_slice(part);
        }
        self.out.drain(..n);
        wr.write_all(&b)
    }
}

/// Which colours the palette has.
#[derive(Clone, Copy, PartialEq)]
pub enum PaletteKind {
    /// made for the picture
    Automatic,
    BlackWhite,
    /// evenly spaced greys
    Grayscale,
    /// the 216 web-safe colours
    Web,
}

/// GIF: `colours` 2..256 (the transparent colour counts in them), the palette, dithering; half transparent
/// pixels are mixed with `matte` (GIF has only fully transparent ones).
#[cfg(test)]
pub fn gif(img: &Image, colours: usize, kind: PaletteKind, dither: Dither, matte: [u8; 3]) -> Vec<u8> {
    let mut v = Vec::new();
    gif_stream(&mut super::stream::ImageRows::new(img), colours, kind, dither, matte, &mut v).unwrap();
    v
}

/// Half transparent pixels laid on the matte.
fn on_matte(rgba: &mut [u8], matte: [u8; 3]) {
    for p in rgba.chunks_exact_mut(4).filter(|p| p[3] >= 128 && p[3] < 255) {
        let a = p[3] as u32;
        for c in 0..3 {
            p[c] = ((p[c] as u32 * a + matte[c] as u32 * (255 - a) + 127) / 255) as u8;
        }
        p[3] = 255;
    }
}

/// GIF of the rows of `src`, written to `wr`. The rows are read twice when the palette is made for the
/// picture (or transparency has to be looked for): first the colours, then the indices.
pub fn gif_stream(src: &mut dyn super::stream::RowSource, colours: usize, kind: PaletteKind, dither: Dither, matte: [u8; 3], wr: &mut dyn std::io::Write) -> std::io::Result<()> {
    let (w, h) = (src.width(), src.height());
    let batch = ((8usize << 20) / (w * 4).max(1)).clamp(1, h.max(1));
    let mut buf = Vec::new();
    // first look: transparency and the colours
    let mut has_alpha = false;
    let mut cols = Colours::new(0);
    if kind == PaletteKind::Automatic || src.alpha() {
        // the colour limit counts the transparent entry: gather for both cases, decide after
        cols = Colours::new(colours.clamp(2, 256));
        let mut y = 0;
        while y < h {
            let n = batch.min(h - y);
            buf.clear();
            super::stream::read_rows(src, &mut buf, n);
            on_matte(&mut buf, matte);
            has_alpha |= buf.chunks_exact(4).any(|p| p[3] < 128);
            if kind == PaletteKind::Automatic {
                cols.add(&buf);
            }
            y += n;
        }
        src.restart();
    }
    let n = colours.clamp(2, 256) - has_alpha as usize;
    let (mut pal, exact) = match kind {
        PaletteKind::Automatic => {
            cols.n = n.max(1);
            palette(cols)
        }
        PaletteKind::BlackWhite => (vec![[0, 0, 0], [255, 255, 255]], false),
        PaletteKind::Grayscale => {
            let k = n.max(2);
            ((0..k).map(|i| [(i * 255 / (k - 1)) as u8; 3]).collect(), false)
        }
        PaletteKind::Web => ((0..216).map(|i| [(i / 36 * 51) as u8, (i / 6 % 6 * 51) as u8, (i % 6 * 51) as u8]).collect(), false),
    };
    // every colour fits: nothing to dither
    let dither = if exact { Dither::None } else { dither };
    let transparent = if has_alpha {
        pal.push([0, 0, 0]);
        Some(pal.len() - 1)
    } else {
        None
    };
    // the table size is a power of two (at least 2 entries)
    let bits = (pal.len().max(2) as f32).log2().ceil().max(1.0) as u32;
    let table = 1usize << bits;
    let mut d = b"GIF89a".to_vec();
    d.extend_from_slice(&(w as u16).to_le_bytes());
    d.extend_from_slice(&(h as u16).to_le_bytes());
    d.push(0x80 | 0x70 | (bits - 1) as u8);
    d.push(0);
    d.push(0);
    for k in 0..table {
        d.extend_from_slice(&pal.get(k).copied().unwrap_or([0, 0, 0]));
    }
    if let Some(t) = transparent {
        d.extend_from_slice(&[0x21, 0xF9, 4, 0x01, 0, 0, t as u8, 0]);
    }
    d.push(0x2C);
    d.extend_from_slice(&[0, 0, 0, 0]);
    d.extend_from_slice(&(w as u16).to_le_bytes());
    d.extend_from_slice(&(h as u16).to_le_bytes());
    d.push(0);
    let min = bits.max(2);
    d.push(min as u8);
    wr.write_all(&d)?;
    // second look: the indices, packed as they come
    let mut ix = Indexer::new(&pal, w, dither, transparent);
    let mut z = Lzw::new(min);
    let mut idx = vec![0u8; w];
    let mut y = 0;
    while y < h {
        let n = batch.min(h - y);
        buf.clear();
        super::stream::read_rows(src, &mut buf, n);
        on_matte(&mut buf, matte);
        for r in 0..n {
            ix.row(&buf[r * w * 4..(r + 1) * w * 4], &mut idx);
            z.push(&idx);
        }
        z.blocks(false, wr)?;
        y += n;
    }
    z.finish();
    z.blocks(true, wr)?;
    wr.write_all(&[0, 0x3B])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_colours_and_transparency() {
        // 5 colours and transparency: every pixel comes back exactly
        let cols = [[255u8, 0, 0], [0, 255, 0], [0, 0, 255], [250, 250, 10], [20, 20, 20]];
        let mut img = Image::new(61, 37);
        for (i, p) in img.rgba.chunks_exact_mut(4).enumerate() {
            let c = cols[(i * 7 / 3) % 5];
            p.copy_from_slice(&[c[0], c[1], c[2], if i % 11 == 0 { 0 } else { 255 }]);
        }
        for dither in [Dither::None, Dither::FloydSteinberg, Dither::Ordered] {
            let d = gif(&img, 256, PaletteKind::Automatic, dither, [255; 3]);
            let back = crate::decode::decode(&d, "gif").ok().unwrap().image;
            for (a, b) in img.rgba.chunks_exact(4).zip(back.rgba.chunks_exact(4)) {
                if a[3] == 0 {
                    assert_eq!(b[3], 0);
                } else {
                    assert_eq!(a, b);
                }
            }
        }
    }

    #[test]
    fn gradient_and_big_lzw() {
        // a smooth gradient with 16 colours: dithering brings the average closer
        let (w, h) = (300u32, 200u32);
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                img.rgba[o..o + 4].copy_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, 128, 255]);
            }
        }
        let blur_err = |d: &[u8]| -> f64 {
            let b = crate::decode::decode(d, "gif").ok().unwrap().image;
            // error of 8 × 8 averages (what the eye sees from a distance)
            let mut e = 0.0;
            for by in 0..(h / 8) as usize {
                for bx in 0..(w / 8) as usize {
                    for c in 0..3 {
                        let (mut s1, mut s2) = (0.0, 0.0);
                        for y in 0..8 {
                            for x in 0..8 {
                                let o = ((by * 8 + y) * w as usize + bx * 8 + x) * 4 + c;
                                s1 += img.rgba[o] as f64;
                                s2 += b.rgba[o] as f64;
                            }
                        }
                        e += ((s1 - s2) / 64.0).abs();
                    }
                }
            }
            e
        };
        let none = blur_err(&gif(&img, 16, PaletteKind::Automatic, Dither::None, [255; 3]));
        let fs = blur_err(&gif(&img, 16, PaletteKind::Automatic, Dither::FloydSteinberg, [255; 3]));
        let ord = blur_err(&gif(&img, 16, PaletteKind::Automatic, Dither::Ordered, [255; 3]));
        println!("none {:.0} fs {:.0} ordered {:.0}", none, fs, ord);
        assert!(fs < none * 0.6 && ord < none);
        // noise: the LZW table fills up and starts again many times
        let mut n = Image::new(400, 400);
        for (i, p) in n.rgba.chunks_exact_mut(4).enumerate() {
            let v = (i as u32).wrapping_mul(2654435761) >> 24;
            p.copy_from_slice(&[v as u8, (v * 3) as u8, (v * 7) as u8, 255]);
        }
        let d = gif(&n, 256, PaletteKind::Automatic, Dither::None, [255; 3]);
        // fixed palettes
        for k in [PaletteKind::BlackWhite, PaletteKind::Grayscale, PaletteKind::Web] {
            assert!(crate::decode::decode(&gif(&img, 16, k, Dither::FloydSteinberg, [255; 3]), "gif").is_ok());
        }
        assert!(crate::decode::decode(&d, "gif").is_ok());
    }

    /// GIF_FILES="a b" GIF_OUT=dir
    #[test]
    #[ignore]
    fn photos() {
        let out = std::env::var("GIF_OUT").unwrap();
        for f in std::env::var("GIF_FILES").unwrap().split_whitespace() {
            let ext = std::path::Path::new(f).extension().unwrap().to_string_lossy().to_lowercase();
            let img = crate::decode::decode(&std::fs::read(f).unwrap(), &ext).ok().unwrap().image;
            let name = std::path::Path::new(f).file_stem().unwrap().to_string_lossy().to_string();
            for (dn, d) in [("none", Dither::None), ("fs", Dither::FloydSteinberg), ("ordered", Dither::Ordered)] {
                let t = std::time::Instant::now();
                let g = gif(&img, 256, PaletteKind::Automatic, d, [255; 3]);
                println!("{} {}x{} {}: {} bytes in {:?}", name, img.w, img.h, dn, g.len(), t.elapsed());
                std::fs::write(format!("{}/{}_{}.gif", out, name, dn), g).unwrap();
            }
        }
    }
}
