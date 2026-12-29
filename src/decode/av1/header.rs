//! Sequence and frame headers of AV1. Only what still pictures need: frames coded without reference to others.

pub struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    pub bad: bool,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Bits { data, pos: 0, bad: false }
    }

    fn bit(&mut self) -> bool {
        let b = self.data.get(self.pos >> 3).copied();
        self.bad |= b.is_none();
        let v = b.unwrap_or(0) >> (7 - (self.pos & 7)) & 1;
        self.pos += 1;
        v != 0
    }

    pub fn u(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |x, _| x << 1 | self.bit() as u32)
    }

    /// Signed number of `n` bits.
    fn s(&mut self, n: u32) -> i32 {
        let v = self.u(n) as i32;
        v - ((v >> (n - 1)) << n)
    }

    /// Number below `n`.
    fn below(&mut self, n: u32) -> u32 {
        let w = n.max(1).ilog2() + 1;
        let m = (1 << w) - n;
        let v = self.u(w - 1);
        if v < m {
            v
        } else {
            (v << 1) - m + self.u(1)
        }
    }

    fn exp_golomb(&mut self) {
        let mut n = 0;
        while !self.bit() {
            n += 1;
            if n >= 32 {
                return;
            }
        }
        self.u(n);
    }

    /// Position of the next whole byte.
    pub fn byte(&self) -> usize {
        self.pos.div_ceil(8)
    }
}

#[derive(Clone, Default)]
pub struct Seq {
    pub reduced: bool,
    timing: bool,
    decoder_model: bool,
    equal_interval: bool,
    removal_len: u32,
    presentation_len: u32,
    /// (idc, has decoder model) of every operating point.
    ops: Vec<(u32, bool)>,
    w_bits: u32,
    h_bits: u32,
    max_w: usize,
    max_h: usize,
    id_len: u32,
    has_ids: bool,
    pub sb128: bool,
    pub filter_intra: bool,
    pub edge_filter: bool,
    screen_tools: u32,
    integer_mv: u32,
    order_hint: bool,
    order_bits: u32,
    superres: bool,
    cdef: bool,
    restoration: bool,
    pub depth: u32,
    pub mono: bool,
    pub ssx: usize,
    pub ssy: usize,
    pub matrix: u32,
    pub full: bool,
    separate_uv_q: bool,
    grain: bool,
}

impl Seq {
    /// Layers of the first operating point, 0 when the stream has none.
    pub fn layers(&self) -> u32 {
        self.ops.first().map_or(0, |o| o.0)
    }

    pub fn read(data: &[u8]) -> Option<Seq> {
        let b = &mut Bits::new(data);
        let mut s = Seq::default();
        let profile = b.u(3);
        b.u(1);
        s.reduced = b.bit();
        if s.reduced {
            b.u(5);
            s.ops.push((0, false));
        } else {
            let mut delay_len = 0;
            s.timing = b.bit();
            if s.timing {
                b.u(32);
                b.u(32);
                s.equal_interval = b.bit();
                if s.equal_interval {
                    b.exp_golomb();
                }
                s.decoder_model = b.bit();
                if s.decoder_model {
                    delay_len = b.u(5) + 1;
                    b.u(32);
                    s.removal_len = b.u(5) + 1;
                    s.presentation_len = b.u(5) + 1;
                }
            }
            let display_delay = b.bit();
            for _ in 0..=b.u(5) {
                let idc = b.u(12);
                if b.u(5) > 7 {
                    b.u(1);
                }
                let model = s.decoder_model && b.bit();
                if model {
                    b.u(delay_len);
                    b.u(delay_len);
                    b.u(1);
                }
                if display_delay && b.bit() {
                    b.u(4);
                }
                s.ops.push((idc, model));
            }
        }
        s.w_bits = b.u(4) + 1;
        s.h_bits = b.u(4) + 1;
        s.max_w = b.u(s.w_bits) as usize + 1;
        s.max_h = b.u(s.h_bits) as usize + 1;
        s.has_ids = !s.reduced && b.bit();
        if s.has_ids {
            let delta = b.u(4) + 2;
            s.id_len = b.u(3) + 1 + delta;
        }
        s.sb128 = b.bit();
        s.filter_intra = b.bit();
        s.edge_filter = b.bit();
        s.screen_tools = 2;
        s.integer_mv = 2;
        if !s.reduced {
            b.u(4); // tools for predicting between frames
            s.order_hint = b.bit();
            if s.order_hint {
                b.u(2);
            }
            if !b.bit() {
                s.screen_tools = b.u(1);
            }
            if s.screen_tools > 0 && !b.bit() {
                s.integer_mv = b.u(1);
            }
            if s.order_hint {
                s.order_bits = b.u(3) + 1;
            }
        }
        s.superres = b.bit();
        s.cdef = b.bit();
        s.restoration = b.bit();
        // colours
        let high = b.bit();
        s.depth = match (profile, high) {
            (2, true) => 10 + 2 * b.u(1),
            (0..=2, _) => 8 + 2 * high as u32,
            _ => return None,
        };
        s.mono = profile != 1 && b.bit();
        let (mut primaries, mut transfer) = (2, 2);
        s.matrix = 2;
        if b.bit() {
            primaries = b.u(8);
            transfer = b.u(8);
            s.matrix = b.u(8);
        }
        (s.ssx, s.ssy) = (1, 1);
        if s.mono {
            s.full = b.bit();
        } else {
            if (primaries, transfer, s.matrix) == (1, 13, 0) {
                s.full = true;
                (s.ssx, s.ssy) = (0, 0);
            } else {
                s.full = b.bit();
                (s.ssx, s.ssy) = match profile {
                    0 => (1, 1),
                    1 => (0, 0),
                    _ if s.depth == 12 => {
                        let x = b.u(1) as usize;
                        (x, if x == 1 { b.u(1) as usize } else { 0 })
                    }
                    _ => (1, 0),
                };
                if s.ssx + s.ssy == 2 {
                    b.u(2);
                }
            }
            s.separate_uv_q = b.bit();
        }
        s.grain = b.bit();
        (!b.bad).then_some(s)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Restore {
    #[default]
    None,
    Wiener,
    SelfGuided,
    Switchable,
}

#[derive(Clone, Default)]
pub struct Grain {
    pub seed: u16,
    pub y: Vec<[u8; 2]>,
    pub from_luma: bool,
    pub cb: Vec<[u8; 2]>,
    pub cr: Vec<[u8; 2]>,
    pub scaling_shift: u32,
    pub lag: usize,
    pub ar_y: Vec<i32>,
    pub ar_cb: Vec<i32>,
    pub ar_cr: Vec<i32>,
    pub ar_shift: u32,
    pub scale_shift: u32,
    /// Multiplier, multiplier of luma and offset, for blue and red.
    pub mult: [[i32; 3]; 2],
    pub overlap: bool,
    pub restricted: bool,
}

/// Everything a frame needs besides its tiles.
#[derive(Clone, Default)]
pub struct Hdr {
    pub adapt: bool,
    pub screen: bool,
    pub intrabc: bool,
    /// Coded size, before widening by super-resolution.
    pub w: usize,
    pub h: usize,
    pub full_w: usize,
    /// Denominator of super-resolution, 8 without it.
    pub denom: usize,
    /// Size in units of 4 pixels, always even.
    pub cols: usize,
    pub rows: usize,
    pub tile_cols: Vec<usize>,
    pub tile_rows: Vec<usize>,
    tile_bits: u32,
    pub tile_size_bytes: usize,
    pub base_q: u8,
    /// Differences of the DC and AC quantizers of the planes; that of luma AC is always 0.
    pub dq: [[i32; 2]; 3],
    /// Quantizer matrices of the planes, 15 means none.
    pub qm: [usize; 3],
    pub seg_on: bool,
    pub seg: [[Option<i32>; 8]; 8],
    pub seg_first: bool,
    pub seg_last: u32,
    pub delta_q: Option<u32>,
    pub delta_lf: Option<u32>,
    pub delta_lf_multi: bool,
    pub lossless: [bool; 8],
    pub all_lossless: bool,
    pub lf: [i32; 4],
    pub lf_sharp: i32,
    lf_delta: bool,
    lf_ref0: i32,
    pub cdef: bool,
    pub cdef_damping: i32,
    pub cdef_bits: u32,
    /// Primary and secondary strength for luma, then for chroma.
    pub cdef_strength: [[u8; 4]; 8],
    pub lr: [Restore; 3],
    pub lr_size: [usize; 3],
    pub tx_select: bool,
    pub reduced_tx: bool,
    pub grain: Option<Grain>,
}

fn log2_for(block: usize, target: usize) -> u32 {
    (0..).find(|k| block << k >= target).unwrap()
}

impl Hdr {
    /// `None` for frames that need other frames, and for damaged headers.
    pub fn read(s: &Seq, b: &mut Bits, temporal: u32, spatial: u32) -> Option<Hdr> {
        let mut h = Hdr::default();
        let (mut key, mut show, mut showable) = (true, true, false);
        let mut resilient = true;
        if !s.reduced {
            if b.bit() {
                return None; // only repeats an earlier frame
            }
            let kind = b.u(2);
            if kind != 0 && kind != 2 {
                return None;
            }
            key = kind == 0;
            show = b.bit();
            if show && s.decoder_model && !s.equal_interval {
                b.u(s.presentation_len);
            }
            showable = if show { !key } else { b.bit() };
            resilient = key && show || b.bit();
        }
        h.adapt = !b.bit();
        h.screen = if s.screen_tools == 2 { b.bit() } else { s.screen_tools != 0 };
        if h.screen && s.integer_mv == 2 {
            b.u(1);
        }
        if s.has_ids {
            b.u(s.id_len);
        }
        let own_size = !s.reduced && b.bit();
        b.u(s.order_bits);
        if s.decoder_model && b.bit() {
            for &(idc, model) in &s.ops {
                if model && (idc == 0 || (idc >> temporal & 1 != 0 && idc >> (spatial + 8) & 1 != 0)) {
                    b.u(s.removal_len);
                }
            }
        }
        if !(key && show) && b.u(8) != 255 && resilient && s.order_hint {
            for _ in 0..8 {
                b.u(s.order_bits);
            }
        }
        // size
        (h.full_w, h.h) = (s.max_w, s.max_h);
        if own_size {
            h.full_w = b.u(s.w_bits) as usize + 1;
            h.h = b.u(s.h_bits) as usize + 1;
        }
        h.denom = if s.superres && b.bit() { b.u(3) as usize + 9 } else { 8 };
        // not below 16, unlike the specification says: so do both libaom and dav1d
        h.w = ((h.full_w * 8 + h.denom / 2) / h.denom).max(h.full_w.min(16));
        if h.w == h.full_w {
            h.denom = 8;
        }
        h.cols = 2 * h.w.div_ceil(8);
        h.rows = 2 * h.h.div_ceil(8);
        if b.bit() {
            b.u(32); // size recommended for showing
        }
        if h.screen && h.full_w == h.w {
            h.intrabc = b.bit();
        }
        if !s.reduced && h.adapt {
            b.u(1);
        }
        h.tiles(s, b)?;
        h.quantizers(s, b);
        h.segments(b);
        if h.base_q > 0 && b.bit() {
            h.delta_q = Some(b.u(2));
            if !h.intrabc && b.bit() {
                h.delta_lf = Some(b.u(2));
                h.delta_lf_multi = b.bit();
            }
        }
        let no_dq = h.dq == [[0; 2]; 3];
        for i in 0..8 {
            h.lossless[i] = h.q_index(i, h.base_q) == 0 && no_dq;
        }
        h.all_lossless = h.lossless.iter().all(|&l| l);
        h.filters(s, b);
        h.tx_select = !h.all_lossless && b.bit();
        h.reduced_tx = b.bit();
        if s.grain && (show || showable) && b.bit() {
            h.grain = Some(Grain::read(s, b)?);
        }
        (!b.bad).then_some(h)
    }

    fn tiles(&mut self, s: &Seq, b: &mut Bits) -> Option<()> {
        let shift = 4 + s.sb128 as usize;
        let (cols, rows) = (self.cols.div_ceil(1 << shift), self.rows.div_ceil(1 << shift));
        let max_w = 4096 >> (shift + 2);
        let max_area = (4096 * 2304) >> (2 * (shift + 2));
        let min_cols = log2_for(max_w, cols);
        let min_all = min_cols.max(log2_for(max_area, rows * cols));
        let grow = |b: &mut Bits, from: u32, n: usize| {
            let to = log2_for(1, n.min(64));
            let mut l = from;
            while l < to && b.bit() {
                l += 1;
            }
            l
        };
        let even = |n: usize, l: u32| (0..n).step_by((n + (1 << l) - 1) >> l).collect::<Vec<_>>();
        let (cl, rl);
        if b.bit() {
            cl = grow(b, min_cols, cols);
            self.tile_cols = even(cols, cl);
            rl = grow(b, min_all.saturating_sub(cl), rows);
            self.tile_rows = even(rows, rl);
        } else {
            let uneven = |b: &mut Bits, n: usize, max: usize| {
                let (mut v, mut at, mut widest) = (vec![], 0, 0);
                while at < n {
                    v.push(at);
                    let size = b.below((n - at).min(max) as u32) as usize + 1;
                    widest = widest.max(size);
                    at += size;
                }
                (v, widest)
            };
            let widest;
            (self.tile_cols, widest) = uneven(b, cols, max_w);
            let area = if min_all > 0 { (rows * cols) >> (min_all + 1) } else { rows * cols };
            (self.tile_rows, _) = uneven(b, rows, (area / widest).max(1));
            cl = log2_for(1, self.tile_cols.len());
            rl = log2_for(1, self.tile_rows.len());
        }
        if self.tile_cols.len() > 64 || self.tile_rows.len() > 64 {
            return None;
        }
        for (v, end) in [(&mut self.tile_cols, self.cols), (&mut self.tile_rows, self.rows)] {
            v.iter_mut().for_each(|x| *x <<= shift);
            v.push(end);
        }
        self.tile_bits = cl + rl;
        if self.tile_bits > 0 {
            b.u(self.tile_bits);
            self.tile_size_bytes = b.u(2) as usize + 1;
        }
        Some(())
    }

    /// First and last tile of a tile group, whose data then start at the next whole byte.
    pub fn tile_group(&self, b: &mut Bits) -> (usize, usize) {
        let n = (self.tile_cols.len() - 1) * (self.tile_rows.len() - 1);
        if n > 1 && b.bit() {
            (b.u(self.tile_bits) as usize, b.u(self.tile_bits) as usize)
        } else {
            (0, n - 1)
        }
    }

    fn quantizers(&mut self, s: &Seq, b: &mut Bits) {
        let delta = |b: &mut Bits| if b.bit() { b.s(7) } else { 0 };
        self.base_q = b.u(8) as u8;
        self.dq[0][0] = delta(b);
        if !s.mono {
            let differ = s.separate_uv_q && b.bit();
            self.dq[1] = [delta(b), delta(b)];
            self.dq[2] = if differ { [delta(b), delta(b)] } else { self.dq[1] };
        }
        self.qm = [15; 3];
        if b.bit() {
            let (y, u) = (b.u(4) as usize, b.u(4) as usize);
            self.qm = [y, u, if s.separate_uv_q { b.u(4) as usize } else { u }];
        }
    }

    fn segments(&mut self, b: &mut Bits) {
        const BITS: [u32; 8] = [8, 6, 6, 6, 6, 3, 0, 0];
        const MAX: [i32; 8] = [255, 63, 63, 63, 63, 7, 0, 0];
        self.seg_on = b.bit();
        if !self.seg_on {
            return;
        }
        for i in 0..8 {
            for j in 0..8 {
                if b.bit() {
                    let v = if j < 5 { b.s(1 + BITS[j]) } else { b.u(BITS[j]) as i32 };
                    self.seg[i][j] = Some(v.clamp(-MAX[j], MAX[j]));
                    self.seg_last = i as u32;
                    self.seg_first |= j >= 5;
                }
            }
        }
    }

    /// Quantizer index of a segment, `q` is the frame's or superblock's.
    pub fn q_index(&self, segment: usize, q: u8) -> u8 {
        (q as i32 + self.seg[segment][0].unwrap_or(0)).clamp(0, 255) as u8
    }

    fn filters(&mut self, s: &Seq, b: &mut Bits) {
        self.lf_ref0 = 1;
        if !self.all_lossless && !self.intrabc {
            self.lf[0] = b.u(6) as i32;
            self.lf[1] = b.u(6) as i32;
            if !s.mono && (self.lf[0] != 0 || self.lf[1] != 0) {
                self.lf[2] = b.u(6) as i32;
                self.lf[3] = b.u(6) as i32;
            }
            self.lf_sharp = b.u(3) as i32;
            self.lf_delta = b.bit();
            if self.lf_delta && b.bit() {
                for i in 0..10 {
                    if b.bit() {
                        let v = b.s(7);
                        if i == 0 {
                            self.lf_ref0 = v;
                        }
                    }
                }
            }
            if s.cdef {
                self.cdef = true;
                self.cdef_damping = b.u(2) as i32 + 3;
                self.cdef_bits = b.u(2);
                for i in 0..1 << self.cdef_bits {
                    let c = &mut self.cdef_strength[i];
                    for p in 0..if s.mono { 1 } else { 2 } {
                        c[2 * p] = b.u(4) as u8;
                        c[2 * p + 1] = b.u(2) as u8;
                        c[2 * p + 1] += (c[2 * p + 1] == 3) as u8;
                    }
                }
            }
        }
        if !(self.all_lossless && self.w == self.full_w) && !self.intrabc && s.restoration {
            let n = if s.mono { 1 } else { 3 };
            for p in 0..n {
                self.lr[p] =
                    [Restore::None, Restore::Switchable, Restore::Wiener, Restore::SelfGuided][b.u(2) as usize];
            }
            if self.lr != [Restore::None; 3] {
                let mut shift = b.u(1);
                if s.sb128 {
                    shift += 1;
                } else if shift > 0 {
                    shift += b.u(1);
                }
                let chroma = self.lr[1] != Restore::None || self.lr[2] != Restore::None;
                let uv = if s.ssx + s.ssy == 2 && chroma { b.u(1) } else { 0 };
                self.lr_size = [64 << shift, 64 << shift >> uv, 64 << shift >> uv];
            }
        }
    }

    /// Strength of the loop filter for luma columns, luma rows, blue and red.
    pub fn lf_levels(&self, segment: usize, delta: &[i32; 4]) -> [u8; 4] {
        std::array::from_fn(|i| {
            let d = delta[if self.delta_lf_multi { i } else { 0 }];
            let mut l = (self.lf[i] + d).clamp(0, 63);
            if let Some(v) = self.seg[segment][1 + i] {
                l = (l + v).clamp(0, 63);
            }
            if self.lf_delta {
                l = (l + (self.lf_ref0 << (l >> 5))).clamp(0, 63);
            }
            l as u8
        })
    }
}

impl Grain {
    fn read(s: &Seq, b: &mut Bits) -> Option<Grain> {
        let mut g = Grain { seed: b.u(16) as u16, ..Default::default() };
        let points = |b: &mut Bits| (0..b.u(4)).map(|_| [b.u(8) as u8, b.u(8) as u8]).collect::<Vec<_>>();
        g.y = points(b);
        g.from_luma = !s.mono && b.bit();
        if !(s.mono || g.from_luma || (s.ssx + s.ssy == 2 && g.y.is_empty())) {
            g.cb = points(b);
            g.cr = points(b);
        }
        // the brightness of the points has to grow
        if g.y.len() > 14 || g.cb.len() > 10 || g.cr.len() > 10 {
            return None;
        }
        if [&g.y, &g.cb, &g.cr].iter().any(|p| p.windows(2).any(|w| w[0][0] >= w[1][0])) {
            return None;
        }
        g.scaling_shift = b.u(2) + 8;
        g.lag = b.u(2) as usize;
        let n = 2 * g.lag * (g.lag + 1);
        let ar = |b: &mut Bits, n: usize| (0..n).map(|_| b.u(8) as i32 - 128).collect::<Vec<_>>();
        let luma = !g.y.is_empty();
        if luma {
            g.ar_y = ar(b, n);
        }
        if g.from_luma || !g.cb.is_empty() {
            g.ar_cb = ar(b, n + luma as usize);
        }
        if g.from_luma || !g.cr.is_empty() {
            g.ar_cr = ar(b, n + luma as usize);
        }
        g.ar_shift = b.u(2) + 6;
        g.scale_shift = b.u(2);
        for (m, p) in g.mult.iter_mut().zip([&g.cb, &g.cr]) {
            if !p.is_empty() {
                *m = [b.u(8) as i32, b.u(8) as i32, b.u(9) as i32];
            }
        }
        g.overlap = b.bit();
        g.restricted = b.bit();
        Some(g)
    }
}
