// DEFLATE decompressor (RFC 1951), own implementation. Used by PNG and TIFF.

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    buf: u64,
    n: u32,
}

impl<'a> Bits<'a> {
    #[inline]
    fn fill(&mut self) {
        while self.n <= 56 {
            let b = if self.pos < self.d.len() { self.d[self.pos] } else { 0 };
            self.pos += 1;
            self.buf |= (b as u64) << self.n;
            self.n += 8;
        }
    }
    #[inline]
    fn get(&mut self, k: u32) -> u32 {
        if k == 0 {
            return 0;
        }
        if self.n < k {
            self.fill();
        }
        let v = (self.buf & ((1u64 << k) - 1)) as u32;
        self.buf >>= k;
        self.n -= k;
        v
    }
    fn overrun(&self) -> bool {
        self.pos > self.d.len() + 16
    }
}

const FAST: u32 = 10;

struct Huff {
    fast: Vec<u32>, // (len << 16) | sym, 0 = slow path
    count: [u16; 16],
    sorted: Vec<u16>,
}

impl Huff {
    fn new(lengths: &[u8]) -> Option<Huff> {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize] += 1;
        }
        count[0] = 0;
        let mut left: i32 = 1;
        for l in 1..16 {
            left <<= 1;
            left -= count[l] as i32;
            if left < 0 {
                return None;
            }
        }
        let mut offs = [0u16; 17];
        for l in 1..16 {
            offs[l + 1] = offs[l] + count[l];
        }
        let mut sorted = vec![0u16; offs[16] as usize];
        for (s, &l) in lengths.iter().enumerate() {
            if l > 0 {
                sorted[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        let mut fast = vec![0u32; 1 << FAST];
        let (mut code, mut idx) = (0u32, 0usize);
        for l in 1..16u32 {
            for _ in 0..count[l as usize] {
                if l <= FAST {
                    let mut rev = 0u32;
                    for b in 0..l {
                        if code & (1 << b) != 0 {
                            rev |= 1 << (l - 1 - b);
                        }
                    }
                    let mut f = rev;
                    while f < (1 << FAST) {
                        fast[f as usize] = (l << 16) | sorted[idx] as u32;
                        f += 1 << l;
                    }
                }
                code += 1;
                idx += 1;
            }
            code <<= 1;
        }
        Some(Huff { fast, count, sorted })
    }

    #[inline]
    fn decode(&self, br: &mut Bits) -> Option<u32> {
        if br.n < 15 {
            br.fill();
        }
        let e = self.fast[(br.buf & ((1 << FAST) - 1)) as usize];
        if e != 0 {
            let l = e >> 16;
            br.buf >>= l;
            br.n -= l;
            return Some(e & 0xffff);
        }
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= ((br.buf >> (len - 1)) & 1) as i32;
            let c = self.count[len] as i32;
            if code - c < first {
                br.buf >>= len;
                br.n -= len as u32;
                return self.sorted.get((index + (code - first)) as usize).map(|&s| s as u32);
            }
            index += c;
            first += c;
            first <<= 1;
            code <<= 1;
        }
        None
    }
}

const LBASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEXT: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DBASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DEXT: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

/// The code tables of a block: fixed (type 1) or read from the stream (type 2).
fn tables(br: &mut Bits, typ: u32) -> Option<(Huff, Huff)> {
    let (lit, dist) = if typ == 1 {
        let mut l = [0u8; 288];
        for (i, v) in l.iter_mut().enumerate() {
            *v = if i < 144 { 8 } else if i < 256 { 9 } else if i < 280 { 7 } else { 8 };
        }
        (Huff::new(&l), Huff::new(&[5u8; 30]))
    } else {
        let hlit = br.get(5) as usize + 257;
        let hdist = br.get(5) as usize + 1;
        let hclen = br.get(4) as usize + 4;
        const ORD: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
        let mut cl = [0u8; 19];
        for &o in ORD.iter().take(hclen) {
            cl[o] = br.get(3) as u8;
        }
        let clh = match Huff::new(&cl) {
            Some(h) => h,
            None => return None,
        };
        let mut lens = vec![0u8; hlit + hdist];
        let mut i = 0;
        while i < lens.len() {
            let s = match clh.decode(br) {
                Some(s) => s,
                None => return None,
            };
            if s < 16 {
                lens[i] = s as u8;
                i += 1;
            } else {
                let (v, rep) = match s {
                    16 => {
                        if i == 0 {
                            return None;
                        }
                        (lens[i - 1], 3 + br.get(2))
                    }
                    17 => (0, 3 + br.get(3)),
                    _ => (0, 11 + br.get(7)),
                };
                for _ in 0..rep {
                    if i < lens.len() {
                        lens[i] = v;
                        i += 1;
                    }
                }
            }
            if br.overrun() {
                return None;
            }
        }
        (Huff::new(&lens[..hlit]), Huff::new(&lens[hlit..]))
    };
    Some((lit?, dist?))
}

/// Inflates raw DEFLATE data into `out` until it is full or the stream ends. Returns bytes written.
pub fn inflate_into(src: &[u8], out: &mut [u8]) -> usize {
    let mut br = Bits { d: src, pos: 0, buf: 0, n: 0 };
    let mut op = 0usize;
    loop {
        if br.overrun() {
            break;
        }
        let last = br.get(1);
        let typ = br.get(2);
        match typ {
            0 => {
                // stored: drop to byte boundary
                let drop = br.n % 8;
                br.get(drop);
                let len = br.get(16) as usize;
                let _nlen = br.get(16);
                for _ in 0..len {
                    if op >= out.len() {
                        return op;
                    }
                    out[op] = br.get(8) as u8;
                    op += 1;
                }
            }
            1 | 2 => {
                let Some((lit, dist)) = tables(&mut br, typ) else { return op };

                loop {
                    let s = match lit.decode(&mut br) {
                        Some(s) => s as usize,
                        None => return op,
                    };
                    if s < 256 {
                        if op >= out.len() {
                            return op;
                        }
                        out[op] = s as u8;
                        op += 1;
                    } else if s == 256 {
                        break;
                    } else {
                        let li = s - 257;
                        if li >= 29 {
                            return op;
                        }
                        let len = LBASE[li] as usize + br.get(LEXT[li] as u32) as usize;
                        let ds = match dist.decode(&mut br) {
                            Some(d) => d as usize,
                            None => return op,
                        };
                        if ds >= 30 {
                            return op;
                        }
                        let dd = DBASE[ds] as usize + br.get(DEXT[ds] as u32) as usize;
                        if dd > op {
                            return op;
                        }
                        let end = (op + len).min(out.len());
                        if dd >= len && end - op == len {
                            out.copy_within(op - dd..op - dd + len, op);
                            op += len;
                        } else {
                            while op < end {
                                out[op] = out[op - dd];
                                op += 1;
                            }
                        }
                        if op >= out.len() {
                            return op;
                        }
                    }
                    if br.overrun() {
                        return op;
                    }
                }
            }
            _ => return op,
        }
        if last == 1 || op >= out.len() {
            break;
        }
    }
    op
}

/// Where a streaming inflate is between calls.
enum State {
    /// before a block header
    Header,
    /// a stored block with this many bytes left
    Stored(usize),
    /// a compressed block
    Codes(Huff, Huff),
    Done,
}

/// DEFLATE inflated a part at a time (for big pictures: the whole result is never in memory). Keeps the
/// last 32 KB it gave, which later back-references may reach.
pub struct Inflater<'a> {
    br: Bits<'a>,
    state: State,
    last: bool,
    /// the 32 KB before, then what this call makes
    win: Vec<u8>,
    /// a copy not finished when the last call had enough: (length left, distance)
    copy: (usize, usize),
}

impl<'a> Inflater<'a> {
    /// `src`: raw DEFLATE data (without the zlib header).
    pub fn new(src: &'a [u8]) -> Self {
        Inflater { br: Bits { d: src, pos: 0, buf: 0, n: 0 }, state: State::Header, last: false, win: Vec::new(), copy: (0, 0) }
    }

    /// Appends up to `want` more bytes to `out`; fewer only at the end of the stream (or on damaged data).
    pub fn read(&mut self, out: &mut Vec<u8>, want: usize) -> usize {
        let base = self.win.len();
        let end = base + want;
        self.win.reserve(want);
        'run: while self.win.len() < end {
            // an unfinished copy first
            while self.copy.0 > 0 && self.win.len() < end {
                let b = self.win[self.win.len() - self.copy.1];
                self.win.push(b);
                self.copy.0 -= 1;
            }
            if self.win.len() >= end {
                break;
            }
            if self.br.overrun() {
                self.state = State::Done;
            }
            match &mut self.state {
                State::Done => break,
                State::Header => {
                    if self.last {
                        self.state = State::Done;
                        continue;
                    }
                    self.last = self.br.get(1) == 1;
                    let typ = self.br.get(2);
                    self.state = match typ {
                        0 => {
                            let drop = self.br.n % 8;
                            self.br.get(drop);
                            let len = self.br.get(16) as usize;
                            let _nlen = self.br.get(16);
                            State::Stored(len)
                        }
                        1 | 2 => match tables(&mut self.br, typ) {
                            Some((l, d)) => State::Codes(l, d),
                            None => State::Done,
                        },
                        _ => State::Done,
                    };
                }
                State::Stored(left) => {
                    while *left > 0 && self.win.len() < end {
                        self.win.push(self.br.get(8) as u8);
                        *left -= 1;
                    }
                    if *left == 0 {
                        self.state = State::Header;
                    }
                }
                State::Codes(lit, dist) => {
                    while self.win.len() < end {
                        let Some(s) = lit.decode(&mut self.br) else {
                            self.state = State::Done;
                            continue 'run;
                        };
                        let s = s as usize;
                        if s < 256 {
                            self.win.push(s as u8);
                        } else if s == 256 {
                            self.state = State::Header;
                            continue 'run;
                        } else {
                            let li = s - 257;
                            if li >= 29 {
                                self.state = State::Done;
                                continue 'run;
                            }
                            // the length's extra bits come before the distance
                            let len = LBASE[li] as usize + self.br.get(LEXT[li] as u32) as usize;
                            let Some(ds) = dist.decode(&mut self.br).map(|d| d as usize).filter(|&d| d < 30) else {
                                self.state = State::Done;
                                continue 'run;
                            };
                            let dd = DBASE[ds] as usize + self.br.get(DEXT[ds] as u32) as usize;
                            if dd > self.win.len() {
                                self.state = State::Done;
                                continue 'run;
                            }
                            self.copy = (len, dd);
                            continue 'run;
                        }
                        if self.br.overrun() {
                            self.state = State::Done;
                            continue 'run;
                        }
                    }
                }
            }
        }
        let made = self.win.len() - base;
        out.extend_from_slice(&self.win[base..]);
        // keep the last 32 KB for back-references
        if self.win.len() > 65536 {
            let cut = self.win.len() - 32768;
            self.win.drain(..cut);
        }
        made
    }
}

/// Inflates a zlib stream (2-byte header, Adler-32 ignored) of unknown size (at most `max` bytes).
pub fn zlib_to_vec(src: &[u8], max: usize) -> Vec<u8> {
    if src.len() < 3 {
        return Vec::new();
    }
    let mut cap = (src.len() * 4).clamp(1024, max.max(1024));
    loop {
        let mut out = vec![0u8; cap];
        let n = inflate_into(&src[2..], &mut out);
        if n < cap || cap >= max {
            out.truncate(n);
            return out;
        }
        cap = (cap * 2).min(max);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn streaming_matches_whole() {
        // text-like data, repeats, noise and stored blocks (Fast on noise), at every level
        let mut data = Vec::new();
        for i in 0..400_000u32 {
            data.push(if i % 9000 < 6000 { b"the quick brown fox "[(i % 20) as usize] } else { (i.wrapping_mul(2654435761) >> 24) as u8 });
        }
        for lv in [crate::decode::encode::Level::Fast, crate::decode::encode::Level::Normal, crate::decode::encode::Level::Best] {
            let z = crate::decode::encode::deflate(&data, lv);
            let mut inf = super::Inflater::new(&z);
            let mut out = Vec::new();
            let mut k = 1usize;
            loop {
                // odd sizes, so calls stop in the middle of copies and blocks
                k = (k * 7919 + 13) % 70_001 + 1;
                if inf.read(&mut out, k) == 0 {
                    break;
                }
            }
            let first = out.iter().zip(&data).position(|(a, b)| a != b);
            assert!(out == data, "len {} vs {}, first diff {:?}", out.len(), data.len(), first);
        }
    }
}
