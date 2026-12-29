// Writers for converting pictures (own code): deflate + PNG, BMP, TGA, metadata for JPEG, and a Lanczos resize.
#[cfg(test)]
use super::Image;

// ---------------------------------------------------------------- deflate (RFC 1951) and zlib (RFC 1950)

/// How hard deflate looks for repeats: Fast / Normal / Best.
#[derive(Clone, Copy, PartialEq)]
pub enum Level {
    Fast,
    Normal,
    Best,
}

struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, v: u32, len: u32) {
        self.acc |= (v as u64) << self.n;
        self.n += len;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    /// Huffman codes go most significant bit first
    fn code(&mut self, c: (u16, u8)) {
        self.put(c.0 as u32, c.1 as u32);
    }
    fn flush(&mut self) {
        if self.n > 0 {
            self.out.push(self.acc as u8);
            self.acc = 0;
            self.n = 0;
        }
    }
}

const LEN_BASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DIST_EXTRA: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
const CL_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

/// length 3..258 → length code (0..28), worked out once
const LEN_CODE: [u8; 259] = {
    let mut t = [0u8; 259];
    let mut l = 3;
    while l < 259 {
        let mut k = 28;
        while LEN_BASE[k] as usize > l {
            k -= 1;
        }
        t[l] = k as u8;
        l += 1;
    }
    t
};
/// distance → code: 1..256 directly, larger ones by (d - 1) >> 7 (as zlib)
const DIST_LO: [u8; 257] = {
    let mut t = [0u8; 257];
    let mut d = 1;
    while d < 257 {
        let mut k = 29;
        while DIST_BASE[k] as usize > d {
            k -= 1;
        }
        t[d] = k as u8;
        d += 1;
    }
    t
};
const DIST_HI: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 2;
    while i < 256 {
        let d = (i << 7) + 1;
        let mut k = 29;
        while DIST_BASE[k] as usize > d {
            k -= 1;
        }
        t[i] = k as u8;
        i += 1;
    }
    t
};

#[inline]
fn len_code(len: usize) -> usize {
    LEN_CODE[len] as usize
}
#[inline]
fn dist_code(dist: usize) -> usize {
    if dist <= 256 { DIST_LO[dist] as usize } else { DIST_HI[(dist - 1) >> 7] as usize }
}

/// Code lengths (at most `limit` bits) for the frequencies: Huffman, with the counts halved until it fits.
pub(super) fn code_lengths(freq: &[u32], limit: u8) -> Vec<u8> {
    let mut f: Vec<u64> = freq.iter().map(|&x| x as u64).collect();
    loop {
        let used: Vec<usize> = (0..f.len()).filter(|&i| f[i] > 0).collect();
        let mut len = vec![0u8; f.len()];
        if used.len() <= 1 {
            for &i in &used {
                len[i] = 1;
            }
            return len;
        }
        // nodes: (weight, index); leaves first, inner nodes after
        let mut parent = vec![usize::MAX; used.len() * 2];
        let mut heap: std::collections::BinaryHeap<std::cmp::Reverse<(u64, usize)>> = used.iter().enumerate().map(|(k, &i)| std::cmp::Reverse((f[i], k))).collect();
        let mut next = used.len();
        while heap.len() > 1 {
            let std::cmp::Reverse((a, ia)) = heap.pop().unwrap();
            let std::cmp::Reverse((b, ib)) = heap.pop().unwrap();
            parent[ia] = next;
            parent[ib] = next;
            heap.push(std::cmp::Reverse((a + b, next)));
            next += 1;
        }
        let mut max = 0;
        for (k, &i) in used.iter().enumerate() {
            let (mut d, mut p) = (0u8, k);
            while parent[p] != usize::MAX {
                p = parent[p];
                d += 1;
            }
            len[i] = d;
            max = max.max(d);
        }
        if max <= limit {
            return len;
        }
        for x in f.iter_mut().filter(|x| **x > 0) {
            *x = (*x >> 1).max(1);
        }
    }
}

/// Canonical codes (bit reversed, ready for the LSB-first writer).
fn canonical(len: &[u8]) -> Vec<(u16, u8)> {
    let mut count = [0u16; 16];
    for &l in len {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut next = [0u16; 16];
    let mut code = 0u16;
    for b in 1..16 {
        code = (code + count[b - 1]) << 1;
        next[b] = code;
    }
    len.iter()
        .map(|&l| {
            if l == 0 {
                return (0, 0);
            }
            let c = next[l as usize];
            next[l as usize] += 1;
            let mut r = 0u16;
            for k in 0..l {
                if c & (1 << k) != 0 {
                    r |= 1 << (l - 1 - k);
                }
            }
            (r, l)
        })
        .collect()
}

/// A token: a literal (< 256), or a match: length << 16 | distance.
const MATCH: u32 = 1 << 31;

fn write_block(bw: &mut Bits, tokens: &[u32], last: bool) {
    let mut lf = vec![0u32; 286];
    let mut df = vec![0u32; 30];
    for &t in tokens {
        if t & MATCH != 0 {
            let (l, d) = (((t & !MATCH) >> 16) as usize, (t & 0xFFFF) as usize);
            lf[257 + len_code(l)] += 1;
            df[dist_code(d)] += 1;
        } else {
            lf[t as usize] += 1;
        }
    }
    lf[256] = 1;
    // at least two codes in each tree (some decoders do not take a single code)
    for f in [&mut lf, &mut df] {
        let used = f.iter().filter(|&&x| x > 0).count();
        for x in f.iter_mut().take(2) {
            if used < 2 && *x == 0 {
                *x = 1;
            }
        }
    }
    let ll = code_lengths(&lf, 15);
    let dl = code_lengths(&df, 15);
    let hlit = (257..=286).rev().find(|&n| ll[n - 1] != 0).unwrap_or(257).max(257);
    let hdist = (1..=30).rev().find(|&n| dl[n - 1] != 0).unwrap_or(1).max(1);
    // the code lengths of both trees, run-length coded
    let seq: Vec<u8> = ll[..hlit].iter().chain(dl[..hdist].iter()).copied().collect();
    let mut rle: Vec<(u8, u8)> = Vec::new(); // (symbol, extra value)
    let mut i = 0;
    while i < seq.len() {
        let v = seq[i];
        let mut run = 1;
        while i + run < seq.len() && seq[i + run] == v {
            run += 1;
        }
        let mut left = run;
        if v == 0 {
            while left >= 11 {
                let n = left.min(138);
                rle.push((18, (n - 11) as u8));
                left -= n;
            }
            if left >= 3 {
                rle.push((17, (left - 3) as u8));
                left = 0;
            }
        } else {
            rle.push((v, 0));
            left -= 1;
            while left >= 3 {
                let n = left.min(6);
                rle.push((16, (n - 3) as u8));
                left -= n;
            }
        }
        for _ in 0..left {
            rle.push((v, 0));
        }
        i += run;
    }
    let mut cf = vec![0u32; 19];
    for &(s, _) in &rle {
        cf[s as usize] += 1;
    }
    let cl = code_lengths(&cf, 7);
    let cc = canonical(&cl);
    let hclen = (4..=19).rev().find(|&n| cl[CL_ORDER[n - 1]] != 0).unwrap_or(4);
    bw.put(last as u32, 1);
    bw.put(2, 2);
    bw.put((hlit - 257) as u32, 5);
    bw.put((hdist - 1) as u32, 5);
    bw.put((hclen - 4) as u32, 4);
    for &k in &CL_ORDER[..hclen] {
        bw.put(cl[k] as u32, 3);
    }
    for &(s, e) in &rle {
        bw.code(cc[s as usize]);
        match s {
            16 => bw.put(e as u32, 2),
            17 => bw.put(e as u32, 3),
            18 => bw.put(e as u32, 7),
            _ => {}
        }
    }
    let lc = canonical(&ll);
    let dc = canonical(&dl);
    for &t in tokens {
        if t & MATCH != 0 {
            let (l, d) = (((t & !MATCH) >> 16) as usize, (t & 0xFFFF) as usize);
            let k = len_code(l);
            bw.code(lc[257 + k]);
            bw.put((l - LEN_BASE[k] as usize) as u32, LEN_EXTRA[k] as u32);
            let j = dist_code(d);
            bw.code(dc[j]);
            bw.put((d - DIST_BASE[j] as usize) as u32, DIST_EXTRA[j] as u32);
        } else {
            bw.code(lc[t as usize]);
        }
    }
    bw.code(lc[256]);
}

/// One part of the data (`data[start..]`, with `data[..start]` as the dictionary of earlier bytes). The part
/// ends on a byte boundary (an empty stored block) unless it is the last one, so parts can be joined.
fn deflate_part(data: &[u8], start: usize, level: Level, last: bool) -> Vec<u8> {
    const WIN: usize = 32768;
    const HBITS: u32 = 15;
    // as zlib: chain length, a match long enough to stop, no lazy look beyond this length, shorter chain when good
    let (chain, nice, max_lazy, good) = match level {
        Level::Fast => (8usize, 16usize, 0usize, 4usize),
        Level::Normal => (32, 32, 16, 8),
        Level::Best => (1024, 258, 258, 32),
    };
    let mut bw = Bits { out: Vec::with_capacity((data.len() - start) / 3 + 64), acc: 0, n: 0 };
    let mut head = vec![u32::MAX; 1 << HBITS];
    let mut prev = vec![u32::MAX; WIN];
    let hash = |p: usize| -> usize { (((data[p] as u32) << 16 | (data[p + 1] as u32) << 8 | data[p + 2] as u32).wrapping_mul(2654435761) >> (32 - HBITS)) as usize };
    let insert = |head: &mut Vec<u32>, prev: &mut Vec<u32>, p: usize| {
        if p + 2 < data.len() {
            let h = hash(p);
            prev[p % WIN] = head[h];
            head[h] = p as u32;
        }
    };
    let find = |head: &Vec<u32>, prev: &Vec<u32>, p: usize, chain: usize, at_least: usize| -> (usize, usize) {
        if p + 2 >= data.len() {
            return (0, 0);
        }
        let max = (data.len() - p).min(258);
        let (mut best, mut dist) = (at_least.max(2), 0usize);
        let mut c = head[hash(p)];
        let mut n = 0;
        while c != u32::MAX && n < chain {
            let q = c as usize;
            if q >= p || p - q > WIN - 1 {
                break;
            }
            // the byte that would make the match longer than the best one decides quickly
            if best < max && data[q + best] == data[p + best] && data[q] == data[p] && data[q + 1] == data[p + 1] {
                // compare 8 bytes at a time
                let mut l = 2;
                while l + 8 <= max {
                    let x = u64::from_le_bytes(data[q + l..q + l + 8].try_into().unwrap()) ^ u64::from_le_bytes(data[p + l..p + l + 8].try_into().unwrap());
                    if x != 0 {
                        l += (x.trailing_zeros() / 8) as usize;
                        break;
                    }
                    l += 8;
                }
                while l < max && data[q + l] == data[p + l] {
                    l += 1;
                }
                if l > best {
                    best = l;
                    dist = p - q;
                    if l >= nice {
                        break;
                    }
                }
            }
            let nc = prev[q % WIN];
            if nc != u32::MAX && nc as usize >= q {
                break;
            }
            c = nc;
            n += 1;
        }
        if dist > 0 && best >= 3 { (best, dist) } else { (0, 0) }
    };
    // the dictionary goes into the hash chains first (the last 32 KB before the part)
    for k in start.saturating_sub(WIN)..start {
        insert(&mut head, &mut prev, k);
    }
    let mut tokens: Vec<u32> = Vec::with_capacity(1 << 16);
    let mut p = start;
    let flush = |bw: &mut Bits, tokens: &mut Vec<u32>| {
        if tokens.len() >= 1 << 15 {
            write_block(bw, tokens, false);
            tokens.clear();
        }
    };
    while p < data.len() {
        let (l, d) = find(&head, &prev, p, chain, 0);
        if l == 0 {
            tokens.push(data[p] as u32);
            insert(&mut head, &mut prev, p);
            p += 1;
            flush(&mut bw, &mut tokens);
            continue;
        }
        insert(&mut head, &mut prev, p);
        // lazy: a longer match starting one byte later is worth a literal first
        if l < max_lazy && p + 1 < data.len() {
            let ch = if l >= good { chain / 4 } else { chain };
            let (l2, d2) = find(&head, &prev, p + 1, ch, l);
            if l2 > l {
                tokens.push(data[p] as u32);
                p += 1;
                tokens.push(MATCH | (l2 as u32) << 16 | d2 as u32);
                for k in p..p + l2 {
                    insert(&mut head, &mut prev, k);
                }
                p += l2;
                flush(&mut bw, &mut tokens);
                continue;
            }
        }
        tokens.push(MATCH | (l as u32) << 16 | d as u32);
        // fast: long matches are not indexed inside (as zlib's fast levels)
        if level != Level::Fast || l <= 16 {
            for k in p + 1..p + l {
                insert(&mut head, &mut prev, k);
            }
        }
        p += l;
        flush(&mut bw, &mut tokens);
    }
    write_block(&mut bw, &tokens, last);
    if !last {
        // empty stored block: the part ends on a byte boundary
        bw.put(0, 3);
        bw.flush();
        bw.out.extend_from_slice(&[0, 0, 0xFF, 0xFF]);
    }
    bw.flush();
    bw.out
}

/// Raw deflate data; large data is compressed in parts of 1 MB on several threads (each part sees the 32 KB
/// before it, so little is lost) and the parts are joined.
pub fn deflate(data: &[u8], level: Level) -> Vec<u8> {
    if data.len() <= PART {
        return deflate_part(data, 0, level, true);
    }
    deflate_parts(data, 0, level, true).concat()
}

const PART: usize = 1 << 20;

/// The deflate parts of `data[start..]` (the bytes before `start` are only the dictionary of the first
/// part); `last`: the final part ends the stream.
fn deflate_parts(data: &[u8], start: usize, level: Level, last: bool) -> Vec<Vec<u8>> {
    let n = (data.len() - start).div_ceil(PART).max(1);
    let threads = super::threads_for((data.len() - start) / 4, 16).min(n);
    let mut parts: Vec<Vec<u8>> = vec![Vec::new(); n];
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<&mut Vec<u8>>> = parts.iter_mut().map(std::sync::Mutex::new).collect();
    std::thread::scope(|sc| {
        for _ in 0..threads.max(1) {
            sc.spawn(|| loop {
                let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if k >= n {
                    break;
                }
                let s = start + k * PART;
                let e = (s + PART).min(data.len());
                let from = s.saturating_sub(32768);
                let out = deflate_part(&data[from..e], s - from, level, last && k + 1 == n);
                **slots[k].lock().unwrap() = out;
            });
        }
    });
    drop(slots);
    parts
}

/// Adler-32 carried on over more data (start with (1, 0)).
fn adler_add(st: (u32, u32), data: &[u8]) -> (u32, u32) {
    let (mut a, mut b) = st;
    for part in data.chunks(5552) {
        for &x in part {
            a += x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (a, b)
}

pub fn adler32(data: &[u8]) -> u32 {
    let (a, b) = adler_add((1, 0), data);
    b << 16 | a
}

pub fn zlib(data: &[u8], level: Level) -> Vec<u8> {
    let mut out = vec![0x78, 0x9C];
    out.extend(deflate(data, level));
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

// ---------------------------------------------------------------- PNG

fn chunk(out: &mut Vec<u8>, t: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let at = out.len();
    out.extend_from_slice(t);
    out.extend_from_slice(body);
    let c = super::png::crc(&out[at..]);
    out.extend_from_slice(&c.to_be_bytes());
}

/// PNG: grey, grey + alpha, RGB or RGBA, whichever the picture needs; the profile and EXIF when given.
#[cfg(test)]
pub fn png(img: &Image, level: Level, icc: Option<&[u8]>, exif: Option<&[u8]>) -> Vec<u8> {
    let mut v = Vec::new();
    png_stream(&mut super::stream::ImageRows::new(img), level, icc, exif, &mut v).unwrap();
    v
}

/// PNG of the rows of `src`, written to `wr` stripe by stripe; the colour type follows what the source says
/// about alpha and grey.
pub fn png_stream(src: &mut dyn super::stream::RowSource, level: Level, icc: Option<&[u8]>, exif: Option<&[u8]>, wr: &mut dyn std::io::Write) -> std::io::Result<()> {
    let (w, h) = (src.width(), src.height());
    let (alpha, grey) = (src.alpha(), src.grey());
    let (ctype, bpp) = match (grey, alpha) {
        (true, false) => (0u8, 1usize),
        (true, true) => (4, 2),
        (false, false) => (2, 3),
        (false, true) => (6, 4),
    };
    let row = w * bpp;
    let mut out = super::png::SIG.to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, ctype, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    if let Some(icc) = icc {
        let mut b = b"ICC Profile\0\0".to_vec();
        b.extend(zlib(icc, Level::Normal));
        chunk(&mut out, b"iCCP", &b);
    }
    if let Some(e) = exif {
        chunk(&mut out, b"eXIf", e);
    }
    // one row in the PNG layout
    let pack = |src: &[u8], o: &mut [u8]| {
        match ctype {
            0 => o.iter_mut().zip(src.chunks_exact(4)).for_each(|(o, p)| *o = p[0]),
            4 => o.chunks_exact_mut(2).zip(src.chunks_exact(4)).for_each(|(o, p)| o.copy_from_slice(&[p[0], p[3]])),
            2 => o.chunks_exact_mut(3).zip(src.chunks_exact(4)).for_each(|(o, p)| o.copy_from_slice(&p[..3])),
            _ => o.copy_from_slice(src),
        }
    };
    // each row gets the filter that leaves the smallest numbers (the usual heuristic); rows are independent
    let filter = |out: &mut [u8], cur: &[u8], prev: &[u8]| {
        let paeth = |a: u8, b: u8, c: u8| -> u8 {
            let (a16, b16, c16) = (a as i16, b as i16, c as i16);
            let p = a16 + b16 - c16;
            let (pa, pb, pc) = ((p - a16).abs(), (p - b16).abs(), (p - c16).abs());
            if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
        };
        let pred = |f: u8, i: usize| -> u8 {
            let a = if i >= bpp { cur[i - bpp] } else { 0 };
            let c = if i >= bpp { prev[i - bpp] } else { 0 };
            match f {
                0 => 0,
                1 => a,
                2 => prev[i],
                3 => ((a as u16 + prev[i] as u16) / 2) as u8,
                _ => paeth(a, prev[i], c),
            }
        };
        let cost = |v: u8| (v as i8).unsigned_abs() as u32;
        let mut sums = [0u32; 5];
        sums[0] = cur.iter().map(|&v| cost(v)).sum();
        sums[2] = cur.iter().zip(prev).map(|(&v, &b)| cost(v.wrapping_sub(b))).sum();
        for i in 0..row {
            let v = cur[i];
            sums[1] += cost(v.wrapping_sub(pred(1, i)));
            sums[3] += cost(v.wrapping_sub(pred(3, i)));
            sums[4] += cost(v.wrapping_sub(pred(4, i)));
        }
        let f = (0..5u8).min_by_key(|&f| sums[f as usize]).unwrap();
        out[0] = f;
        for i in 0..row {
            out[1 + i] = cur[i].wrapping_sub(pred(f, i));
        }
    };
    // filtered and compressed in stripes of about 32 MB, straight into IDAT chunks: a big picture never has
    // its filtered rows or its compressed data in memory twice
    let stripe = ((32usize << 20) / (row + 1)).max(1).min(h);
    let threads = super::threads_for(w * h, 16);
    let mut raw: Vec<u8> = Vec::new();
    let mut adler = (1u32, 0u32);
    let mut first = true;
    let mut buf: Vec<u8> = Vec::new();
    // the last row of the stripe before (in the PNG layout; zeros above the first row)
    let mut above = vec![0u8; row];
    let rw = w * 4;
    for y0 in (0..h).step_by(stripe) {
        let rows = stripe.min(h - y0);
        buf.clear();
        super::stream::read_rows(src, &mut buf, rows);
        // the end of the stripe before: the dictionary of the first part
        let keep = raw.len().min(32768);
        raw.drain(..raw.len() - keep);
        raw.resize(keep + rows * (row + 1), 0);
        let rows_per = rows.div_ceil(threads).max(1);
        let (buf_r, above_r) = (&buf, &above);
        super::par_chunks(&mut raw[keep..], rows_per * (row + 1), |k, chunk| {
            let (mut cur, mut prev) = (vec![0u8; row], vec![0u8; row]);
            for (r, o) in chunk.chunks_mut(row + 1).enumerate() {
                let i = k * rows_per + r;
                if r == 0 {
                    if i == 0 {
                        prev.copy_from_slice(above_r);
                    } else {
                        pack(&buf_r[(i - 1) * rw..i * rw], &mut prev);
                    }
                } else {
                    std::mem::swap(&mut cur, &mut prev);
                }
                pack(&buf_r[i * rw..(i + 1) * rw], &mut cur);
                filter(o, &cur, &prev);
            }
        });
        pack(&buf[(rows - 1) * rw..rows * rw], &mut above);
        adler = adler_add(adler, &raw[keep..]);
        let last = y0 + rows == h;
        let parts = deflate_parts(&raw, keep, level, last);
        let np = parts.len();
        for (i, mut p) in parts.into_iter().enumerate() {
            if first {
                p.splice(0..0, [0x78, 0x9C]);
                first = false;
            }
            if last && i + 1 == np {
                p.extend_from_slice(&(adler.1 << 16 | adler.0).to_be_bytes());
            }
            chunk(&mut out, b"IDAT", &p);
        }
        wr.write_all(&out)?;
        out.clear();
    }
    chunk(&mut out, b"IEND", &[]);
    wr.write_all(&out)
}

// ---------------------------------------------------------------- BMP, TGA

/// A file being written that can also be written out of order (rows stored from the bottom).
pub trait WriteSeek: std::io::Write + std::io::Seek {}
impl<T: std::io::Write + std::io::Seek> WriteSeek for T {}

/// BMP: 24-bit, or 32-bit with transparency (BITMAPV4HEADER with an alpha mask).
#[cfg(test)]
pub fn bmp(img: &Image) -> Vec<u8> {
    let mut c = std::io::Cursor::new(Vec::new());
    bmp_stream(&mut super::stream::ImageRows::new(img), &mut c).unwrap();
    c.into_inner()
}

/// Rows from `src` written at their places in a file stored from the bottom: each batch of rows is one
/// block of the file, its rows in reverse order.
fn write_bottom_up(src: &mut dyn super::stream::RowSource, wr: &mut dyn WriteSeek, off: u64, row: usize, mut conv: impl FnMut(&[u8], &mut Vec<u8>)) -> std::io::Result<()> {
    use std::io::SeekFrom;
    let (w, h) = (src.width(), src.height());
    let batch = ((8usize << 20) / (w * 4).max(1)).clamp(1, h.max(1));
    let (mut buf, mut out) = (Vec::new(), Vec::new());
    let mut y = 0;
    while y < h {
        let n = batch.min(h - y);
        buf.clear();
        super::stream::read_rows(src, &mut buf, n);
        out.clear();
        for r in (0..n).rev() {
            let at = out.len();
            conv(&buf[r * w * 4..(r + 1) * w * 4], &mut out);
            out.resize(at + row, 0);
        }
        // rows y .. y+n are file rows h-y-n .. h-y
        wr.seek(SeekFrom::Start(off + ((h - y - n) * row) as u64))?;
        wr.write_all(&out)?;
        y += n;
    }
    wr.seek(SeekFrom::End(0))?;
    Ok(())
}

/// BMP of the rows of `src` (rows from the bottom, as every program reads them).
pub fn bmp_stream(src: &mut dyn super::stream::RowSource, wr: &mut dyn WriteSeek) -> std::io::Result<()> {
    let (w, h) = (src.width(), src.height());
    let alpha = src.alpha();
    let (bpp, hdr) = if alpha { (4usize, 108usize) } else { (3, 40) };
    let row = (w * bpp + 3) & !3;
    let off = 14 + hdr;
    let size = off + row * h;
    let mut out = Vec::with_capacity(off);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(off as u32).to_le_bytes());
    out.extend_from_slice(&(hdr as u32).to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&((bpp * 8) as u16).to_le_bytes());
    out.extend_from_slice(&(if alpha { 3u32 } else { 0 }).to_le_bytes()); // BI_BITFIELDS / BI_RGB
    out.extend_from_slice(&((row * h) as u32).to_le_bytes());
    for v in [2835u32, 2835, 0, 0] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    if alpha {
        for m in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
            out.extend_from_slice(&m.to_le_bytes());
        }
        out.extend_from_slice(b"BGRs"); // LCS_sRGB
        out.extend_from_slice(&[0; 48]);
    }
    wr.write_all(&out)?;
    write_bottom_up(src, wr, off as u64, row, |px, o| {
        for p in px.chunks_exact(4) {
            o.extend_from_slice(&[p[2], p[1], p[0]]);
            if alpha {
                o.push(p[3]);
            }
        }
    })
}

/// TGA: 24-bit, or 32-bit with transparency; run-length packed when `rle`; rows from the top, or from the
/// bottom (`bottom_up`, what older programs expect).
#[cfg(test)]
pub fn tga(img: &Image, rle: bool, bottom_up: bool) -> Vec<u8> {
    let mut c = std::io::Cursor::new(Vec::new());
    tga_stream(&mut super::stream::ImageRows::new(img), rle, bottom_up, &mut c).unwrap();
    c.into_inner()
}

/// One TGA row (BGR(A)), run-length packed when `rle` (packets do not cross rows).
fn tga_row(px: &[u8], bpp: usize, rle: bool, out: &mut Vec<u8>) {
    let row: Vec<[u8; 4]> = px.chunks_exact(4).map(|p| [p[2], p[1], p[0], p[3]]).collect();
    let w = row.len();
    if !rle {
        for p in &row {
            out.extend_from_slice(&p[..bpp]);
        }
        return;
    }
    let mut i = 0;
    while i < w {
        let mut run = 1;
        while i + run < w && run < 128 && row[i + run] == row[i] {
            run += 1;
        }
        if run >= 2 {
            out.push(0x80 | (run - 1) as u8);
            out.extend_from_slice(&row[i][..bpp]);
            i += run;
        } else {
            let mut n = 1;
            while i + n < w && n < 128 && !(i + n + 1 < w && row[i + n] == row[i + n + 1]) {
                n += 1;
            }
            out.push((n - 1) as u8);
            for p in &row[i..i + n] {
                out.extend_from_slice(&p[..bpp]);
            }
            i += n;
        }
    }
}

/// TGA of the rows of `src`. Rows from the bottom with RLE have different lengths: they are packed in
/// memory and written at the end (the packed data, not the picture).
pub fn tga_stream(src: &mut dyn super::stream::RowSource, rle: bool, bottom_up: bool, wr: &mut dyn WriteSeek) -> std::io::Result<()> {
    let (w, h) = (src.width(), src.height());
    let alpha = src.alpha();
    let bpp = if alpha { 4 } else { 3 };
    let mut out = vec![0u8, 0, if rle { 10 } else { 2 }, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.push((bpp * 8) as u8);
    out.push(if bottom_up { 0 } else { 0x20 } | if alpha { 8 } else { 0 });
    wr.write_all(&out)?;
    if bottom_up && !rle {
        write_bottom_up(src, wr, 18, w * bpp, |px, o| tga_row(px, bpp, false, o))?;
    } else {
        let mut packed: Vec<Vec<u8>> = Vec::new();
        let batch = ((8usize << 20) / (w * 4).max(1)).clamp(1, h.max(1));
        let mut buf = Vec::new();
        let mut y = 0;
        while y < h {
            let n = batch.min(h - y);
            buf.clear();
            super::stream::read_rows(src, &mut buf, n);
            out.clear();
            for r in 0..n {
                let mut o = Vec::new();
                tga_row(&buf[r * w * 4..(r + 1) * w * 4], bpp, rle, if bottom_up { &mut o } else { &mut out });
                if bottom_up {
                    packed.push(o);
                }
            }
            wr.write_all(&out)?;
            y += n;
        }
        for p in packed.iter().rev() {
            wr.write_all(p)?;
        }
    }
    let mut tail = vec![0u8; 8];
    tail.extend_from_slice(b"TRUEVISION-XFILE.\0");
    wr.write_all(&tail)
}

// ---------------------------------------------------------------- JPEG metadata

/// Puts EXIF (a TIFF structure) and an ICC profile into a JPEG made by the encoder (after its first segments).
#[cfg(test)]
pub fn jpeg_with_meta(jpeg: Vec<u8>, exif: Option<&[u8]>, icc: Option<&[u8]>) -> Vec<u8> {
    let segs = jpeg_meta(exif, icc);
    if segs.is_empty() || jpeg.len() < 4 {
        return jpeg;
    }
    // after SOI and a JFIF APP0, if there is one
    let mut at = 2;
    if jpeg[2] == 0xFF && jpeg[3] == 0xE0 && jpeg.len() > 6 {
        at = 4 + u16::from_be_bytes([jpeg[4], jpeg[5]]) as usize;
    }
    let mut out = Vec::with_capacity(jpeg.len() + segs.len());
    out.extend_from_slice(&jpeg[..at]);
    out.extend(segs);
    out.extend_from_slice(&jpeg[at..]);
    out
}

/// The APP1 (EXIF) and APP2 (ICC, in parts) segments of a JPEG.
pub fn jpeg_meta(exif: Option<&[u8]>, icc: Option<&[u8]>) -> Vec<u8> {
    let mut segs: Vec<u8> = Vec::new();
    if let Some(e) = exif.filter(|e| e.len() + 8 <= 65535) {
        segs.extend_from_slice(&[0xFF, 0xE1]);
        segs.extend_from_slice(&((e.len() + 8) as u16).to_be_bytes());
        segs.extend_from_slice(b"Exif\0\0");
        segs.extend_from_slice(e);
    }
    if let Some(icc) = icc {
        let parts: Vec<&[u8]> = icc.chunks(65519).collect();
        for (k, part) in parts.iter().enumerate() {
            segs.extend_from_slice(&[0xFF, 0xE2]);
            segs.extend_from_slice(&((part.len() + 16) as u16).to_be_bytes());
            segs.extend_from_slice(b"ICC_PROFILE\0");
            segs.push((k + 1) as u8);
            segs.push(parts.len() as u8);
            segs.extend_from_slice(part);
        }
    }
    segs
}

/// Sets the EXIF orientation to 1 (the pixels were turned already).
pub fn exif_upright(tiff: &mut [u8]) {
    if tiff.len() < 8 {
        return;
    }
    let le = &tiff[0..2] == b"II";
    let r16 = |d: &[u8], p: usize| if le { u16::from_le_bytes([d[p], d[p + 1]]) } else { u16::from_be_bytes([d[p], d[p + 1]]) };
    let r32 = |d: &[u8], p: usize| if le { u32::from_le_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]]) } else { u32::from_be_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]]) };
    let ifd = r32(tiff, 4) as usize;
    if ifd + 2 > tiff.len() {
        return;
    }
    let n = r16(tiff, ifd) as usize;
    for i in 0..n {
        let e = ifd + 2 + i * 12;
        if e + 12 > tiff.len() {
            return;
        }
        if r16(tiff, e) == 0x0112 {
            let v = if le { 1u16.to_le_bytes() } else { 1u16.to_be_bytes() };
            tiff[e + 8..e + 10].copy_from_slice(&v);
            return;
        }
    }
}

// ---------------------------------------------------------------- resize

/// Lanczos-3 resampling (weighted by alpha, so transparent pixels do not darken the edges).
/// How pixels are mixed when the size changes.
#[derive(Clone, Copy, PartialEq)]
pub enum Resample {
    Lanczos,
    Bicubic,
    Bilinear,
    /// the nearest pixel, nothing mixed (pixel art, textures)
    Nearest,
}

#[cfg(test)]
pub fn resize_with(img: &Image, nw: u32, nh: u32, filter: Resample) -> Image {
    let (w, h) = (img.w as usize, img.h as usize);
    let (nw, nh) = (nw.max(1) as usize, nh.max(1) as usize);
    if (w, h) == (nw, nh) {
        return img.clone();
    }
    if filter == Resample::Nearest {
        let mut out = Image::new(nw as u32, nh as u32);
        for y in 0..nh {
            let sy = ((y as f64 + 0.5) * h as f64 / nh as f64) as usize;
            for x in 0..nw {
                let sx = ((x as f64 + 0.5) * w as f64 / nw as f64) as usize;
                let s = (sy.min(h - 1) * w + sx.min(w - 1)) * 4;
                out.rgba[(y * nw + x) * 4..(y * nw + x) * 4 + 4].copy_from_slice(&img.rgba[s..s + 4]);
            }
        }
        return out;
    }
    let tx = super::stream::weights(w, nw, filter);
    let ty = super::stream::weights(h, nh, filter);
    // premultiplied floats, made as the pixels are read
    let pre = |p: &[u8]| -> [f32; 4] {
        let a = p[3] as f32 / 255.0;
        [p[0] as f32 * a, p[1] as f32 * a, p[2] as f32 * a, p[3] as f32]
    };
    // the output in bands of rows: each band resamples across only the source rows it needs, so a big
    // picture never has a full float copy (16 bytes a pixel) in memory
    // (enlarging: taller bands, fewer source rows resampled twice at band edges)
    let band_rows = 32 * nh.div_ceil(h).max(1);
    let mut out = Image::new(nw as u32, nh as u32);
    let threads = super::threads_for(nw * nh.max(h / 4), 16);
    let rows_per = nh.div_ceil(threads).max(1);
    super::par_chunks(&mut out.rgba, rows_per * nw * 4, |k, chunk| {
        let mut mid: Vec<[f32; 4]> = Vec::new();
        for (bi, band) in chunk.chunks_mut(band_rows * nw * 4).enumerate() {
            let y0 = k * rows_per + bi * band_rows;
            let rows = band.len() / (nw * 4);
            // source rows of this band
            let lo = ty[y0].0;
            let hi = (y0..y0 + rows).map(|y| ty[y].0 + ty[y].1.len()).max().unwrap_or(lo).max(lo);
            // horizontal: those rows at the new width
            mid.clear();
            mid.resize((hi - lo) * nw, [0f32; 4]);
            for (r, mrow) in mid.chunks_mut(nw).enumerate() {
                let srow = &img.rgba[(lo + r) * w * 4..(lo + r + 1) * w * 4];
                for (x, o) in mrow.iter_mut().enumerate() {
                    let (l, ws) = &tx[x];
                    let mut acc = [0f32; 4];
                    for (j, wt) in ws.iter().enumerate() {
                        let s = pre(&srow[(l + j) * 4..(l + j) * 4 + 4]);
                        for c in 0..4 {
                            acc[c] += s[c] * wt;
                        }
                    }
                    *o = acc;
                }
            }
            // vertical
            for (r, out_row) in band.chunks_mut(nw * 4).enumerate() {
                let (l, ws) = &ty[y0 + r];
                for x in 0..nw {
                    let mut acc = [0f32; 4];
                    for (j, wt) in ws.iter().enumerate() {
                        let s = mid[(l - lo + j) * nw + x];
                        for c in 0..4 {
                            acc[c] += s[c] * wt;
                        }
                    }
                    let a = acc[3].clamp(0.0, 255.0);
                    let o = &mut out_row[x * 4..x * 4 + 4];
                    if a > 0.0 {
                        let k = 255.0 / a;
                        for c in 0..3 {
                            o[c] = (acc[c] * k).round().clamp(0.0, 255.0) as u8;
                        }
                    }
                    o[3] = a.round() as u8;
                }
            }
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(w: u32, h: u32, alpha: bool) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                let v = [(x * 7 % 256) as u8, (y * 3 % 256) as u8, ((x ^ y) % 256) as u8, if alpha { ((x + y) % 256) as u8 } else { 255 }];
                img.rgba[o..o + 4].copy_from_slice(&v);
            }
        }
        img
    }

    #[test]
    fn deflate_round_trip() {
        let mut data: Vec<u8> = Vec::new();
        for i in 0..200_000u32 {
            data.push(if i % 1000 < 500 { (i % 7) as u8 } else { (i.wrapping_mul(2654435761) >> 24) as u8 });
        }
        for lv in [Level::Fast, Level::Normal, Level::Best] {
            for d in [&data[..], &[][..], &[5u8][..], &[1u8, 1, 1, 1, 1, 1, 1, 1][..]] {
                let z = zlib(d, lv);
                let back = super::super::inflate::zlib_to_vec(&z, 1 << 24);
                assert_eq!(back, d, "len {}", d.len());
            }
        }
        assert!(zlib(&data, Level::Normal).len() < data.len() * 6 / 10);
    }

    #[test]
    fn png_bmp_tga_round_trip() {
        for alpha in [false, true] {
            let img = sample(83, 41, alpha);
            for (ext, d) in [("png", png(&img, Level::Normal, None, None)), ("bmp", bmp(&img)), ("tga", tga(&img, true, false)), ("tga", tga(&img, false, true))] {
                let p = crate::decode::decode(&d, ext).ok().unwrap_or_else(|| panic!("{} alpha {}", ext, alpha));
                assert_eq!(p.image.rgba, img.rgba, "{} alpha {}", ext, alpha);
            }
        }
        // grey picture: PNG colour type 0
        let mut g = sample(20, 20, false);
        for p in g.rgba.chunks_exact_mut(4) {
            p[1] = p[0];
            p[2] = p[0];
        }
        let d = png(&g, Level::Fast, None, None);
        assert_eq!(d[25], 0);
        assert_eq!(crate::decode::decode(&d, "png").ok().unwrap().image.rgba, g.rgba);
    }

    #[test]
    fn resize_keeps_flat_colour() {
        let mut img = Image::new(100, 60);
        for p in img.rgba.chunks_exact_mut(4) {
            p.copy_from_slice(&[200, 100, 50, 255]);
        }
        for (w, h) in [(37, 22), (250, 150), (1, 1)] {
            for f in [Resample::Lanczos, Resample::Bicubic, Resample::Bilinear, Resample::Nearest] {
                let r = resize_with(&img, w, h, f);
                assert_eq!((r.w, r.h), (w, h));
                assert!(r.rgba.chunks_exact(4).all(|p| p == [200, 100, 50, 255]));
            }
        }
    }

    /// ENC_FILES="a b" ENC_OUT=dir: PNG of real pictures at every level (size, time)
    #[test]
    #[ignore]
    fn png_levels() {
        let dir = std::env::var("ENC_OUT").unwrap();
        for f in std::env::var("ENC_FILES").unwrap().split_whitespace() {
            let d = std::fs::read(f).unwrap();
            let ext = std::path::Path::new(f).extension().unwrap().to_string_lossy().to_lowercase();
            let img = crate::decode::decode(&d, &ext).ok().unwrap().image;
            let name = std::path::Path::new(f).file_stem().unwrap().to_string_lossy().to_string();
            for (n, lv) in [("fast", Level::Fast), ("normal", Level::Normal), ("best", Level::Best)] {
                let t = std::time::Instant::now();
                let p = png(&img, lv, None, None);
                println!("{} {}x{} {}: {} bytes in {:?}", name, img.w, img.h, n, p.len(), t.elapsed());
                std::fs::write(format!("{}/{}_{}.png", dir, name, n), p).unwrap();
            }
        }
    }

    /// ENC_OUT=dir: writes samples for checking with other programs
    #[test]
    #[ignore]
    fn write_samples() {
        let dir = std::env::var("ENC_OUT").unwrap();
        let img = sample(300, 200, true);
        std::fs::write(format!("{}/s.png", dir), png(&img, Level::Best, None, Some(b"MM\0*\0\0\0\x08\0\0"))).unwrap();
        std::fs::write(format!("{}/s.bmp", dir), bmp(&img)).unwrap();
        std::fs::write(format!("{}/s.tga", dir), tga(&img, true, false)).unwrap();
        std::fs::write(format!("{}/s_raw.tga", dir), tga(&img, false, true)).unwrap();
        let o = sample(300, 200, false);
        std::fs::write(format!("{}/s24.bmp", dir), bmp(&o)).unwrap();
        std::fs::write(format!("{}/s24.png", dir), png(&o, Level::Fast, None, None)).unwrap();
        let j = super::super::jpeg_enc::encode(&o, 90, [255, 255, 255]);
        std::fs::write(format!("{}/s.jpg", dir), jpeg_with_meta(j, Some(b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0"), None)).unwrap();
        let mut data = Vec::new();
        for i in 0..3_000_000u32 {
            data.push(if i % 4096 < 3000 { (i / 13 % 251) as u8 } else { (i.wrapping_mul(2654435761) >> 24) as u8 });
        }
        std::fs::write(format!("{}/data.bin", dir), &data).unwrap();
        for (n, lv) in [("fast", Level::Fast), ("normal", Level::Normal), ("best", Level::Best)] {
            let t = std::time::Instant::now();
            let z = zlib(&data, lv);
            println!("{} {} -> {} in {:?}", n, data.len(), z.len(), t.elapsed());
            std::fs::write(format!("{}/data_{}.z", dir, n), z).unwrap();
        }
    }
}

#[cfg(test)]
mod table_test {
    #[test]
    fn code_tables() {
        for l in 3..=258usize {
            assert_eq!(super::len_code(l), super::LEN_BASE.iter().rposition(|&b| b as usize <= l).unwrap(), "len {}", l);
        }
        for d in 1..=32768usize {
            assert_eq!(super::dist_code(d), super::DIST_BASE.iter().rposition(|&b| b as usize <= d).unwrap(), "dist {}", d);
        }
    }
}
