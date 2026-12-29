//! Arithmetic (symbol) decoder of AV1 tile data.

pub struct Sym<'a> {
    data: &'a [u8],
    pos: usize,
    /// Inverted bits of the stream, the 15 bits being compared are at bits 48..=62.
    dif: u64,
    rng: u32,
    /// Valid bits in `dif`, counted from bit 62 down.
    bits: i32,
    /// Probabilities adapt to what was decoded.
    adapt: bool,
}

impl<'a> Sym<'a> {
    pub fn new(data: &'a [u8], adapt: bool) -> Self {
        let mut s = Sym { data, pos: 0, dif: 0, rng: 1 << 15, bits: 0, adapt };
        s.refill();
        s
    }

    /// True when the decoder went well past the end of its data, so the file is cut or damaged.
    pub fn overrun(&self) -> bool {
        (self.pos as i64 * 8 - self.bits as i64) > self.data.len() as i64 * 8
    }

    #[inline(always)]
    fn refill(&mut self) {
        if let Some(b) = self.data.get(self.pos..self.pos + 8) {
            // whole bytes that fit under the valid bits
            let n = ((63 - self.bits) >> 3) as usize;
            let v = !u64::from_be_bytes(b.try_into().unwrap());
            let keep = v >> (64 - 8 * n) << (64 - 8 * n);
            self.dif |= keep >> (1 + self.bits);
            self.pos += n;
            self.bits += 8 * n as i32;
        } else {
            while self.bits <= 55 {
                // past the end the stream continues with zero bits
                let v = !self.data.get(self.pos).copied().unwrap_or(0);
                self.dif |= (v as u64) << (55 - self.bits);
                self.pos += 1;
                self.bits += 8;
            }
        }
    }

    #[inline(always)]
    fn take(&mut self, low: u32, rng: u32) {
        self.dif -= (low as u64) << 48;
        let d = rng.leading_zeros() - 16;
        self.rng = rng << d;
        self.dif <<= d;
        self.bits -= d as i32;
        if self.bits < 15 {
            self.refill();
        }
    }

    /// One symbol of `L - 1` possible values; `cdf` ends with its counter.
    #[inline(always)]
    pub fn sym<const L: usize>(&mut self, cdf: &mut [u16; L]) -> usize {
        let n = L - 1;
        let v = (self.dif >> 48) as u32;
        let r = self.rng >> 8;
        let mut prev = self.rng;
        let mut cur;
        let mut s = 0;
        loop {
            cur = ((r * (cdf[s] >> 6) as u32) >> 1) + 4 * (n - 1 - s) as u32;
            if v >= cur || s == n - 1 {
                break;
            }
            prev = cur;
            s += 1;
        }
        self.take(cur, prev - cur);
        if self.adapt {
            let c = cdf[n];
            let rate = 3 + (c > 15) as u32 + (c > 31) as u32 + n.ilog2().min(2);
            for (i, p) in cdf[..n - 1].iter_mut().enumerate() {
                if i < s {
                    *p += (32768 - *p) >> rate;
                } else {
                    *p -= *p >> rate;
                }
            }
            cdf[n] = c + (c < 32) as u16;
        }
        s
    }

    #[inline(always)]
    pub fn flag(&mut self, cdf: &mut [u16; 3]) -> bool {
        self.sym(cdf) != 0
    }

    /// Yes/no with a fixed probability; `p` is 32768 - the probability of no.
    #[inline(always)]
    pub fn fixed(&mut self, p: u32) -> bool {
        let v = (self.dif >> 48) as u32;
        let cur = (((self.rng >> 8) * (p >> 6)) >> 1) + 4;
        if v >= cur {
            self.take(cur, self.rng - cur);
            false
        } else {
            self.take(0, cur);
            true
        }
    }

    #[inline(always)]
    pub fn bit(&mut self) -> u32 {
        self.fixed(1 << 14) as u32
    }

    pub fn bits(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |x, _| 2 * x + self.bit())
    }

    /// A number below `n`, all about equally probable.
    pub fn uniform(&mut self, n: u32) -> u32 {
        let w = n.ilog2() + 1;
        let m = (1 << w) - n;
        let v = self.bits(w - 1);
        if v < m {
            v
        } else {
            (v << 1) - m + self.bit()
        }
    }
}
