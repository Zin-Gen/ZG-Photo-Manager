//! Reading of tiles: partitions, modes, palettes and coefficients of blocks, with their reconstruction.

use super::header::{Hdr, Restore, Seq};
use super::pred::{self, Edges};
use super::sym::Sym;
use super::tab::*;
use super::tx;

pub const DC: u8 = 0;
pub const V: u8 = 1;
pub const D67: u8 = 8;
pub const SMOOTH: u8 = 9;
pub const SMOOTH_H: u8 = 11;
const CFL: u8 = 13;

const IDTX: u8 = 9;
/// Transform types by the number read, for each set.
const INTRA_SET1: [u8; 7] = [IDTX, 0, 10, 11, 3, 1, 2];
const INTRA_SET2: [u8; 5] = [IDTX, 0, 3, 1, 2];
const INTER_SET1: [u8; 16] = [IDTX, 10, 11, 12, 13, 14, 15, 0, 1, 2, 4, 5, 3, 6, 7, 8];
const INTER_SET2: [u8; 12] = [IDTX, 10, 11, 0, 1, 2, 4, 5, 3, 6, 7, 8];

/// Settings of loop restoration of one unit.
#[derive(Clone, Copy, Default)]
pub struct Unit {
    pub kind: Restore,
    pub wiener: [[i32; 3]; 2],
    pub set: usize,
    pub xqd: [i32; 2],
}

/// Samples of one plane, `stride` a row.
#[derive(Default, Clone)]
pub struct Plane {
    pub d: Vec<u16>,
    pub stride: usize,
}

/// What is known about every 4x4 square of a tile or frame that the filters need later.
#[derive(Default, Clone)]
pub struct Info {
    pub stride: usize,
    pub skip: Vec<bool>,
    pub level: Vec<[u8; 4]>,
    /// Transform sizes of luma and of chroma, the latter by squares of the chroma plane.
    pub tx: [Vec<u8>; 2],
    /// Number of the CDEF setting of every 64x64 square, -1 for none.
    pub cdef: Vec<i8>,
}

/// Neighbour data for reading further blocks; `size` 255 means not decoded yet.
#[derive(Clone, Copy)]
struct Mi {
    size: u8,
    ymode: u8,
    uvmode: u8,
    skip: bool,
    inter: bool,
    seg: u8,
    tx: u8,
    pal: [u8; 2],
}

/// The block being decoded.
#[derive(Clone, Copy, Default)]
struct Block {
    r: usize,
    c: usize,
    size: usize,
    bw4: usize,
    bh4: usize,
    chroma: bool,
    /// Whether there is something above and to the left, for luma and for chroma.
    up: [bool; 2],
    left: [bool; 2],
    skip: bool,
    inter: bool,
    seg: usize,
    lossless: bool,
    ymode: u8,
    uvmode: u8,
    angle: [i32; 2],
    cfl: [i32; 2],
    filter: Option<usize>,
    pal: [usize; 2],
    tx: usize,
    mv: [i32; 2],
    /// Quantizers of the planes for DC and AC.
    q: [[u32; 2]; 3],
}

pub struct Tile<'a> {
    s: &'a Seq,
    h: &'a Hdr,
    sym: Sym<'a>,
    cdf: Box<Cdf>,
    /// Position and size of the tile in units of 4 pixels; all other positions count from its corner.
    pub r0: usize,
    pub c0: usize,
    pub rows: usize,
    pub cols: usize,
    planes: usize,
    pub px: [Plane; 3],
    pub info: Info,
    mi: Vec<Mi>,
    mv: Vec<[i32; 2]>,
    /// Level and DC sign contexts of the planes.
    above: [Vec<[u8; 2]>; 3],
    left: [[[u8; 2]; 32]; 3],
    pal_above: Vec<[[u16; 8]; 2]>,
    pal_left: [[[u16; 8]; 2]; 32],
    pal: [[u16; 8]; 3],
    maps: [Vec<u8>; 2],
    /// Which 4x4 squares of the superblock are decoded, with one more row and column in front.
    done: [[[bool; 35]; 35]; 3],
    /// Transform types of luma of the superblock.
    tx_types: [[u8; 32]; 32],
    q_index: u8,
    read_deltas: bool,
    lf_delta: [i32; 4],
    luma_end: [usize; 2],
    pub units: Vec<(usize, usize, Unit)>,
    ref_wiener: [[[i32; 3]; 2]; 3],
    ref_xqd: [[i32; 2]; 3],
    levels: Vec<u8>,
    coef: Box<[i32; 1024]>,
    edges: Box<Edges>,
    tmp: Box<tx::Work>,
}

/// The file is damaged.
pub struct Bad;

impl<'a> Tile<'a> {
    pub fn new(s: &'a Seq, h: &'a Hdr, data: &'a [u8], tr: usize, tc: usize) -> Option<Self> {
        let (r0, c0) = (h.tile_rows[tr], h.tile_cols[tc]);
        let (rows, cols) = (h.tile_rows[tr + 1] - r0, h.tile_cols[tc + 1] - c0);
        let sb = if s.sb128 { 32 } else { 16 };
        let (ar, ac) = (rows.next_multiple_of(sb), cols.next_multiple_of(sb));
        let planes = if s.mono { 1 } else { 3 };
        let plane = |p: usize| {
            let (x, y) = if p == 0 { (0, 0) } else { (s.ssx, s.ssy) };
            Some(match p < planes {
                true => Plane { d: super::super::zeroed(ac * 4 * (ar * 4) >> (x + y))?, stride: ac * 4 >> x },
                false => Plane::default(),
            })
        };
        let n = ar * ac;
        let none = Mi { size: 255, ymode: 0, uvmode: 0, skip: false, inter: false, seg: 0, tx: 0, pal: [0; 2] };
        Some(Tile {
            s,
            h,
            sym: Sym::new(data, h.adapt),
            cdf: Box::new(Cdf::new(h.base_q)),
            r0,
            c0,
            rows,
            cols,
            planes,
            px: [plane(0)?, plane(1)?, plane(2)?],
            info: Info {
                stride: ac,
                skip: vec![false; n],
                level: vec![[0; 4]; n],
                tx: [vec![0; n], vec![0; if s.mono { 0 } else { n }]],
                cdef: vec![-1; ar.div_ceil(16) * ac.div_ceil(16)],
            },
            mi: vec![none; n],
            mv: vec![[0; 2]; if h.intrabc { n } else { 0 }],
            above: std::array::from_fn(|_| vec![[0; 2]; ac]),
            left: [[[0; 2]; 32]; 3],
            pal_above: vec![[[0; 8]; 2]; if h.screen { ac } else { 0 }],
            pal_left: [[[0; 8]; 2]; 32],
            pal: [[0; 8]; 3],
            maps: std::array::from_fn(|_| vec![0; if h.screen { 64 * 64 } else { 0 }]),
            done: [[[false; 35]; 35]; 3],
            tx_types: [[0; 32]; 32],
            q_index: h.base_q,
            read_deltas: false,
            lf_delta: [0; 4],
            luma_end: [0; 2],
            units: vec![],
            ref_wiener: [[[3, -7, 15]; 2]; 3],
            ref_xqd: [[-32, 31]; 3],
            levels: vec![0; 36 * 40 + 256],
            coef: Box::new([0; 1024]),
            edges: Box::new(Edges::new()),
            tmp: Box::new(tx::Work::new()),
        })
    }

    pub fn decode(&mut self) -> Result<(), Bad> {
        let (size, step) = if self.s.sb128 { (15, 32) } else { (12, 16) };
        for r in (0..self.rows).step_by(step) {
            self.left = [[[0; 2]; 32]; 3];
            for c in (0..self.cols).step_by(step) {
                self.read_deltas = self.h.delta_q.is_some();
                self.clear_done(r, c, step);
                self.restoration(r, c, step);
                self.partition(r, c, size)?;
                if self.sym.overrun() {
                    return Err(Bad);
                }
            }
        }
        Ok(())
    }

    fn ss(&self, p: usize) -> (usize, usize) {
        if p == 0 {
            (0, 0)
        } else {
            (self.s.ssx, self.s.ssy)
        }
    }

    fn clear_done(&mut self, r: usize, c: usize, step: usize) {
        for p in 0..self.planes {
            let (sx, sy) = self.ss(p);
            let (w, h) = ((self.cols - c) >> sx, (self.rows - r) >> sy);
            // index 0 is position -1
            for y in 0..=(step >> sy) + 1 {
                for x in 0..=(step >> sx) + 1 {
                    self.done[p][y][x] = if y == 0 { x < w + 1 } else { x == 0 && y < h + 1 };
                }
            }
            self.done[p][(step >> sy) + 1][0] = false;
        }
    }

    // ---- loop restoration settings, stored with the superblock where the unit begins

    fn restoration(&mut self, r: usize, c: usize, step: usize) {
        for p in 0..self.planes {
            let kind = self.h.lr[p];
            if kind == Restore::None {
                continue;
            }
            let (sx, sy) = self.ss(p);
            let size = self.h.lr_size[p];
            let (rows, cols) = super::lr_units(self.h, p, sx, sy);
            let (r, c) = (r + self.r0, c + self.c0);
            let (num, den) = match self.h.denom {
                8 => (4 >> sx, size),
                d => ((4 >> sx) * d, size * 8),
            };
            let ys = (r * (4 >> sy)).div_ceil(size)..rows.min(((r + step) * (4 >> sy)).div_ceil(size));
            let xs = (c * num).div_ceil(den)..cols.min(((c + step) * num).div_ceil(den));
            for y in ys {
                for x in xs.clone() {
                    let u = self.restoration_unit(p, kind);
                    self.units.push((p, y * cols + x, u));
                }
            }
        }
    }

    fn restoration_unit(&mut self, p: usize, kind: Restore) -> Unit {
        let (sym, cdf) = (&mut self.sym, &mut self.cdf);
        let kind = match kind {
            Restore::Wiener if !sym.flag(&mut cdf.wiener) => Restore::None,
            Restore::SelfGuided if !sym.flag(&mut cdf.sgrproj) => Restore::None,
            Restore::Switchable => {
                [Restore::None, Restore::Wiener, Restore::SelfGuided][sym.sym(&mut cdf.restoration)]
            }
            k => k,
        };
        let mut u = Unit { kind, ..Default::default() };
        match kind {
            Restore::Wiener => {
                for pass in 0..2 {
                    for j in (p > 0) as usize..3 {
                        let (lo, hi) = ([-5, -23, -17][j], [10, 8, 46][j]);
                        let v = near(sym, lo, hi + 1, j as u32 + 1, self.ref_wiener[p][pass][j]);
                        u.wiener[pass][j] = v;
                        self.ref_wiener[p][pass][j] = v;
                    }
                }
            }
            Restore::SelfGuided => {
                u.set = sym.bits(4) as usize;
                for i in 0..2 {
                    let (lo, hi) = ([-96, -32][i], [31, 95][i]);
                    let v = if SGR_PARAMS[u.set][i * 2] != 0 {
                        near(sym, lo, hi + 1, 4, self.ref_xqd[p][i])
                    } else if i == 1 {
                        (128 - self.ref_xqd[p][0]).clamp(lo, hi)
                    } else {
                        0
                    };
                    u.xqd[i] = v;
                    self.ref_xqd[p][i] = v;
                }
            }
            _ => {}
        }
        u
    }

    // ---- blocks

    fn at(&self, r: usize, c: usize) -> &Mi {
        &self.mi[r * self.info.stride + c]
    }

    fn partition(&mut self, r: usize, c: usize, size: usize) -> Result<(), Bad> {
        if r >= self.rows || c >= self.cols {
            return Ok(());
        }
        let half = NUM_4X4_BLOCKS_WIDE[size] as usize >> 1;
        let quarter = half >> 1;
        let (has_rows, has_cols) = (r + half < self.rows, c + half < self.cols);
        let kind = if size < 3 {
            0
        } else if !has_rows && !has_cols {
            3
        } else {
            let bsl = MI_WIDTH_LOG2[size];
            let above = r > 0 && MI_WIDTH_LOG2[self.at(r - 1, c).size as usize] < bsl;
            let left = c > 0 && MI_HEIGHT_LOG2[self.at(r, c - 1).size as usize] < bsl;
            let ctx = left as usize * 2 + above as usize;
            let (sym, cdf) = (&mut self.sym, &mut self.cdf);
            if has_rows && has_cols {
                match bsl {
                    1 => sym.sym(&mut cdf.part8[ctx]),
                    2 => sym.sym(&mut cdf.part16[ctx]),
                    3 => sym.sym(&mut cdf.part32[ctx]),
                    4 => sym.sym(&mut cdf.part64[ctx]),
                    _ => sym.sym(&mut cdf.part128[ctx]),
                }
            } else {
                // part of the block is outside the picture, only two of the choices remain
                let p: &[u16] = match bsl {
                    1 => &cdf.part8[ctx],
                    2 => &cdf.part16[ctx],
                    3 => &cdf.part32[ctx],
                    4 => &cdf.part64[ctx],
                    _ => &cdf.part128[ctx],
                };
                let prob = |i: usize| (if i == 0 { 32768 } else { p[i - 1] as u32 }) - p[i] as u32;
                let kinds: &[usize] = match (has_cols, size) {
                    (_, 3) => &[if has_cols { 2 } else { 1 }, 3],
                    (true, 15) => &[2, 3, 4, 6, 7],
                    (true, _) => &[2, 3, 4, 6, 7, 9],
                    (false, 15) => &[1, 3, 4, 5, 6],
                    (false, _) => &[1, 3, 4, 5, 6, 8],
                };
                let split = kinds.iter().map(|&k| prob(k)).sum();
                match sym.fixed(split) {
                    true => 3,
                    false => 2 - has_cols as usize,
                }
            }
        };
        let sub = PARTITION_SUBSIZE[kind][size] as usize;
        let split = PARTITION_SUBSIZE[3][size] as usize;
        let (r2, c2) = (r + half, c + half);
        if sub >= 22 || (self.planes > 1 && SUBSAMPLED_SIZE[sub][self.s.ssx][self.s.ssy] >= 22) {
            return Err(Bad);
        }
        match kind {
            0 => self.block(r, c, sub),
            1 => {
                self.block(r, c, sub)?;
                if has_rows { self.block(r2, c, sub) } else { Ok(()) }
            }
            2 => {
                self.block(r, c, sub)?;
                if has_cols { self.block(r, c2, sub) } else { Ok(()) }
            }
            3 => {
                self.partition(r, c, sub)?;
                self.partition(r, c2, sub)?;
                self.partition(r2, c, sub)?;
                self.partition(r2, c2, sub)
            }
            4 => {
                self.block(r, c, split)?;
                self.block(r, c2, split)?;
                self.block(r2, c, sub)
            }
            5 => {
                self.block(r, c, sub)?;
                self.block(r2, c, split)?;
                self.block(r2, c2, split)
            }
            6 => {
                self.block(r, c, split)?;
                self.block(r2, c, split)?;
                self.block(r, c2, sub)
            }
            7 => {
                self.block(r, c, sub)?;
                self.block(r, c2, split)?;
                self.block(r2, c2, split)
            }
            8 => {
                for i in 0..4 {
                    if i < 3 || r + quarter * i < self.rows {
                        self.block(r + quarter * i, c, sub)?;
                    }
                }
                Ok(())
            }
            _ => {
                for i in 0..4 {
                    if i < 3 || c + quarter * i < self.cols {
                        self.block(r, c + quarter * i, sub)?;
                    }
                }
                Ok(())
            }
        }
    }

    fn block(&mut self, r: usize, c: usize, size: usize) -> Result<(), Bad> {
        let (ssx, ssy) = (self.s.ssx, self.s.ssy);
        let (bw4, bh4) = (NUM_4X4_BLOCKS_WIDE[size] as usize, NUM_4X4_BLOCKS_HIGH[size] as usize);
        let mut b = Block { r, c, size, bw4, bh4, ..Default::default() };
        b.chroma = self.planes > 1 && !(bh4 == 1 && ssy == 1 && r & 1 == 0) && !(bw4 == 1 && ssx == 1 && c & 1 == 0);
        b.up = [r > 0, b.chroma && if ssy == 1 && bh4 == 1 { r > 1 } else { r > 0 }];
        b.left = [c > 0, b.chroma && if ssx == 1 && bw4 == 1 { c > 1 } else { c > 0 }];
        self.modes(&mut b)?;
        self.palette_maps(&b);
        self.tx_size(&mut b);
        if b.skip {
            for p in 0..if b.chroma { 3 } else { 1 } {
                let (sx, sy) = self.ss(p);
                self.above[p][c >> sx..(c + bw4) >> sx].fill([0; 2]);
                let y = r & 31;
                self.left[p][y >> sy..(y + bh4) >> sy].fill([0; 2]);
            }
        }
        // what the following blocks look at
        let stride = self.info.stride;
        let level = self.h.lf_levels(b.seg, &self.lf_delta);
        let mi = Mi {
            size: size as u8,
            ymode: b.ymode,
            uvmode: b.uvmode,
            skip: b.skip,
            inter: b.inter,
            seg: b.seg as u8,
            tx: 0,
            pal: [b.pal[0] as u8, b.pal[1] as u8],
        };
        for y in r..r + bh4 {
            let row = y * stride + c..y * stride + c + bw4;
            for m in &mut self.mi[row.clone()] {
                *m = Mi { tx: m.tx, ..mi };
            }
            self.info.skip[row.clone()].fill(b.skip);
            self.info.level[row.clone()].fill(level);
            if self.h.intrabc {
                self.mv[row].fill(b.mv);
            }
        }
        for i in 0..2 {
            if b.pal[i] > 0 {
                let colors = self.pal[i];
                self.pal_above[c..c + bw4].iter_mut().for_each(|p| p[i] = colors);
                self.pal_left[r & 31..(r & 31) + bh4].iter_mut().for_each(|p| p[i] = colors);
            }
        }
        if b.inter {
            self.copy_block(&b)?;
        }
        self.quantizers(&mut b);
        self.residual(&b);
        Ok(())
    }

    fn quantizers(&self, b: &mut Block) {
        let q = match self.h.delta_q {
            Some(_) => self.q_index,
            None => self.h.base_q,
        };
        let q = self.h.q_index(b.seg, q) as i32;
        let t = (self.s.depth as usize - 8) / 2;
        for p in 0..3 {
            let i = |d: i32| (q + d).clamp(0, 255) as usize;
            b.q[p] = [DC_QLOOKUP[t][i(self.h.dq[p][0])] as u32, AC_QLOOKUP[t][i(self.h.dq[p][1])] as u32];
        }
    }

    fn modes(&mut self, b: &mut Block) -> Result<(), Bad> {
        let (r, c) = (b.r, b.c);
        if self.h.seg_first {
            self.segment(b);
        }
        b.skip = if self.h.seg_first && self.h.seg[b.seg][6].is_some() {
            true
        } else {
            let above = r > 0 && self.at(r - 1, c).skip;
            let left = c > 0 && self.at(r, c - 1).skip;
            self.sym.flag(&mut self.cdf.skip[above as usize + left as usize])
        };
        if !self.h.seg_first {
            self.segment(b);
        }
        b.lossless = self.h.lossless[b.seg];
        self.read_cdef(b);
        self.read_q_delta(b);
        if self.h.intrabc && self.sym.flag(&mut self.cdf.intrabc) {
            b.inter = true;
            return self.read_mv(b);
        }
        const CTX: [u8; 13] = [0, 1, 2, 3, 4, 4, 4, 4, 3, 0, 1, 2, 0];
        let above = if r > 0 { self.at(r - 1, c).ymode } else { DC };
        let left = if c > 0 { self.at(r, c - 1).ymode } else { DC };
        let (above, left) = (CTX[above as usize] as usize, CTX[left as usize] as usize);
        b.ymode = self.sym.sym(&mut self.cdf.y_mode[above][left]) as u8;
        b.angle[0] = self.angle(b.size, b.ymode);
        let (w, h) = (b.bw4 * 4, b.bh4 * 4);
        if b.chroma {
            let cfl = match b.lossless {
                true => SUBSAMPLED_SIZE[b.size][self.s.ssx][self.s.ssy] == 0,
                false => w.max(h) <= 32,
            };
            b.uvmode = match cfl {
                true => self.sym.sym(&mut self.cdf.uv_cfl[b.ymode as usize]),
                false => self.sym.sym(&mut self.cdf.uv_nocfl[b.ymode as usize]),
            } as u8;
            if b.uvmode == CFL {
                let signs = self.sym.sym(&mut self.cdf.cfl_sign) + 1;
                let (u, v) = (signs / 3, signs % 3);
                for (i, s, ctx) in [(0, u, (u * 3 + v).wrapping_sub(3)), (1, v, (v * 3 + u).wrapping_sub(3))] {
                    if s != 0 {
                        let a = self.sym.sym(&mut self.cdf.cfl_alpha[ctx]) as i32 + 1;
                        b.cfl[i] = if s == 1 { -a } else { a };
                    }
                }
            }
            b.angle[1] = self.angle(b.size, b.uvmode);
        }
        if self.h.screen && b.size >= 3 && w <= 64 && h <= 64 {
            self.palettes(b);
        }
        if self.s.filter_intra
            && b.ymode == DC
            && b.pal[0] == 0
            && w.max(h) <= 32
            && self.sym.flag(&mut self.cdf.filter_intra[b.size])
        {
            b.filter = Some(self.sym.sym(&mut self.cdf.filter_intra_mode));
        }
        Ok(())
    }

    fn angle(&mut self, size: usize, mode: u8) -> i32 {
        if size >= 3 && (V..=D67).contains(&mode) {
            self.sym.sym(&mut self.cdf.angle[(mode - V) as usize]) as i32 - 3
        } else {
            0
        }
    }

    fn segment(&mut self, b: &mut Block) {
        if !self.h.seg_on {
            return;
        }
        let (r, c) = (b.r, b.c);
        let seg = |r: usize, c: usize| self.at(r, c).seg as i32;
        let u = if r > 0 { seg(r - 1, c) } else { -1 };
        let l = if c > 0 { seg(r, c - 1) } else { -1 };
        let ul = if r > 0 && c > 0 { seg(r - 1, c - 1) } else { -1 };
        let pred = match (u, l) {
            (-1, -1) => 0,
            (-1, l) => l,
            (u, -1) => u,
            _ if ul == u => u,
            _ => l,
        };
        b.seg = if b.skip {
            pred
        } else {
            let ctx = match () {
                _ if ul < 0 => 0,
                _ if ul == u && ul == l => 2,
                _ if ul == u || ul == l || u == l => 1,
                _ => 0,
            };
            let d = self.sym.sym(&mut self.cdf.segment[ctx]) as i32;
            let max = self.h.seg_last as i32 + 1;
            let near = |d: i32| if d & 1 != 0 { pred + ((d + 1) >> 1) } else { pred - (d >> 1) };
            let v = if pred == 0 {
                d
            } else if pred >= max - 1 {
                max - d - 1
            } else if 2 * pred < max {
                if d <= 2 * pred { near(d) } else { d }
            } else if d <= 2 * (max - pred - 1) {
                near(d)
            } else {
                max - (d + 1)
            };
            v.clamp(0, self.h.seg_last as i32)
        } as usize;
    }

    fn read_cdef(&mut self, b: &Block) {
        if b.skip || !self.h.cdef {
            return;
        }
        let stride = self.info.stride.div_ceil(16);
        let (r, c) = (b.r / 16, b.c / 16);
        if self.info.cdef[r * stride + c] < 0 {
            let v = self.sym.bits(self.h.cdef_bits) as i8;
            for y in r..r + b.bh4.div_ceil(16) {
                self.info.cdef[y * stride + c..][..b.bw4.div_ceil(16)].fill(v);
            }
        }
    }

    fn read_q_delta(&mut self, b: &Block) {
        let read = std::mem::take(&mut self.read_deltas);
        let whole = if self.s.sb128 { 15 } else { 12 };
        if !read || (b.size == whole && b.skip) {
            return;
        }
        let (sym, cdf) = (&mut self.sym, &mut self.cdf);
        let delta = |sym: &mut Sym, cdf: &mut [u16; 5]| {
            let mut v = sym.sym(cdf) as i32;
            if v == 3 {
                let n = sym.bits(3) + 1;
                v = sym.bits(n) as i32 + (1 << n) + 1;
            }
            if v != 0 && sym.bit() != 0 { -v } else { v }
        };
        if let Some(res) = self.h.delta_q {
            let d = delta(sym, &mut cdf.delta_q);
            if d != 0 {
                self.q_index = (self.q_index as i32 + (d << res)).clamp(1, 255) as u8;
            }
        }
        if let Some(res) = self.h.delta_lf {
            if self.h.delta_lf_multi {
                for i in 0..if self.planes > 1 { 4 } else { 2 } {
                    let d = delta(sym, &mut cdf.delta_lf_multi[i]);
                    self.lf_delta[i] = (self.lf_delta[i] + (d << res)).clamp(-63, 63);
                }
            } else {
                let d = delta(sym, &mut cdf.delta_lf);
                self.lf_delta[0] = (self.lf_delta[0] + (d << res)).clamp(-63, 63);
            }
        }
    }

    // ---- palettes

    /// Colours of the neighbours, merged and without repeating.
    fn palette_cache(&self, b: &Block, p: usize) -> ([u16; 16], usize) {
        let (r, c) = (b.r, b.c);
        let up = if r % 16 != 0 { self.at(r - 1, c).pal[p] as usize } else { 0 };
        let left = if c > 0 { self.at(r, c - 1).pal[p] as usize } else { 0 };
        let (up, left) = (&self.pal_above[c][p][..up], &self.pal_left[r & 31][p][..left]);
        let (mut i, mut j, mut n) = (0, 0, 0);
        let mut out = [0; 16];
        while i < up.len() || j < left.len() {
            let v = if j == left.len() || (i < up.len() && up[i] <= left[j]) {
                i += 1;
                if j < left.len() && left[j] == up[i - 1] {
                    j += 1;
                }
                up[i - 1]
            } else {
                j += 1;
                left[j - 1]
            };
            if n == 0 || out[n - 1] != v {
                out[n] = v;
                n += 1;
            }
        }
        (out, n)
    }

    fn palettes(&mut self, b: &mut Block) {
        let depth = self.s.depth;
        let max = (1i32 << depth) - 1;
        let bctx = (MI_WIDTH_LOG2[b.size] + MI_HEIGHT_LOG2[b.size] - 2) as usize;
        let (r, c) = (b.r, b.c);
        if b.ymode == DC {
            let up = r > 0 && self.at(r - 1, c).pal[0] > 0;
            let left = c > 0 && self.at(r, c - 1).pal[0] > 0;
            if self.sym.flag(&mut self.cdf.pal_y[bctx][up as usize + left as usize]) {
                b.pal[0] = self.sym.sym(&mut self.cdf.pal_y_size[bctx]) + 2;
                self.palette_colors(b, 0);
            }
        }
        if b.chroma && b.uvmode == DC && self.sym.flag(&mut self.cdf.pal_uv[(b.pal[0] > 0) as usize]) {
            b.pal[1] = self.sym.sym(&mut self.cdf.pal_uv_size[bctx]) + 2;
            self.palette_colors(b, 1);
            let sym = &mut self.sym;
            let v = &mut self.pal[2];
            if sym.bit() != 0 {
                let bits = depth - 4 + sym.bits(2);
                v[0] = sym.bits(depth) as u16;
                for i in 1..b.pal[1] {
                    let mut d = sym.bits(bits) as i32;
                    if d != 0 && sym.bit() != 0 {
                        d = -d;
                    }
                    v[i] = ((v[i - 1] as i32 + d) & max) as u16;
                }
            } else {
                for x in &mut v[..b.pal[1]] {
                    *x = sym.bits(depth) as u16;
                }
            }
        }
    }

    fn palette_colors(&mut self, b: &Block, p: usize) {
        let depth = self.s.depth;
        let max = (1i32 << depth) - 1;
        let (cache, cached) = self.palette_cache(b, p);
        let sym = &mut self.sym;
        let n = b.pal[p];
        let out = &mut self.pal[p];
        let mut i = 0;
        for &v in &cache[..cached] {
            if i == n {
                break;
            }
            if sym.bit() != 0 {
                out[i] = v;
                i += 1;
            }
        }
        if i < n {
            out[i] = sym.bits(depth) as u16;
            i += 1;
            if i < n {
                let mut bits = depth - 3 + sym.bits(2);
                while i < n {
                    let d = sym.bits(bits) as i32 + (p == 0) as i32;
                    let v = (out[i - 1] as i32 + d).min(max);
                    out[i] = v as u16;
                    let range = max + (p == 1) as i32 - v;
                    // bits to tell apart that many values
                    bits = bits.min(if range < 2 { 0 } else { (range - 1).ilog2() + 1 });
                    i += 1;
                }
            }
        }
        out[..n].sort_unstable();
    }

    fn palette_maps(&mut self, b: &Block) {
        for p in 0..2 {
            let n = b.pal[p];
            if n == 0 {
                continue;
            }
            let (sx, sy) = self.ss(p);
            // chroma of a block 4 wide or high covers the block before it, too
            let more = |n4: usize, s: usize| if n4 << 2 >> s < 4 { 2 } else { 0 };
            let (mx, my) = (more(b.bw4, sx), more(b.bh4, sy));
            let (w, h) = ((b.bw4 * 4 >> sx) + mx, (b.bh4 * 4 >> sy) + my);
            let (seen_w, seen_h) = (w.min(((self.cols - b.c) * 4 >> sx) + mx), h.min(((self.rows - b.r) * 4 >> sy) + my));
            let (sym, cdf) = (&mut self.sym, &mut self.cdf);
            let map = &mut self.maps[p];
            map[0] = sym.uniform(n as u32) as u8;
            for i in 1..seen_w + seen_h - 1 {
                for x in ((i + 1).saturating_sub(seen_h)..=i.min(seen_w - 1)).rev() {
                    let y = i - x;
                    let at = y * 64 + x;
                    // up to three neighbours, the likely colours first
                    let (ctx, order) = if y == 0 {
                        (0, [map[at - 1], 255, 255])
                    } else if x == 0 {
                        (0, [map[at - 64], 255, 255])
                    } else {
                        let (l, ul, u) = (map[at - 1], map[at - 65], map[at - 64]);
                        if l == ul && l == u {
                            (4, [l, 255, 255])
                        } else if l == u {
                            (3, [l, ul, 255])
                        } else if l == ul {
                            (2, [l, u, 255])
                        } else if ul == u {
                            (2, [u, l, 255])
                        } else {
                            (1, [l.min(u), l.max(u), ul])
                        }
                    };
                    let v = match (n, p) {
                        (2, 0) => sym.sym(&mut cdf.pal2_y[ctx]),
                        (3, 0) => sym.sym(&mut cdf.pal3_y[ctx]),
                        (4, 0) => sym.sym(&mut cdf.pal4_y[ctx]),
                        (5, 0) => sym.sym(&mut cdf.pal5_y[ctx]),
                        (6, 0) => sym.sym(&mut cdf.pal6_y[ctx]),
                        (7, 0) => sym.sym(&mut cdf.pal7_y[ctx]),
                        (_, 0) => sym.sym(&mut cdf.pal8_y[ctx]),
                        (2, _) => sym.sym(&mut cdf.pal2_uv[ctx]),
                        (3, _) => sym.sym(&mut cdf.pal3_uv[ctx]),
                        (4, _) => sym.sym(&mut cdf.pal4_uv[ctx]),
                        (5, _) => sym.sym(&mut cdf.pal5_uv[ctx]),
                        (6, _) => sym.sym(&mut cdf.pal6_uv[ctx]),
                        (7, _) => sym.sym(&mut cdf.pal7_uv[ctx]),
                        _ => sym.sym(&mut cdf.pal8_uv[ctx]),
                    } as u8;
                    map[at] = nth_color(order, v);
                }
            }
            for y in 0..seen_h {
                let last = map[y * 64 + seen_w - 1];
                map[y * 64 + seen_w..y * 64 + w].fill(last);
            }
            for y in seen_h..h {
                map.copy_within((seen_h - 1) * 64..(seen_h - 1) * 64 + w, y * 64);
            }
        }
    }

    // ---- transform sizes

    fn tx_above(&self, b: &Block, r: usize, c: usize) -> usize {
        if r == b.r {
            if r == 0 {
                return 64;
            }
            let m = self.at(r - 1, c);
            if m.skip && m.inter {
                return 4 << MI_WIDTH_LOG2[m.size as usize];
            }
        }
        1 << TX_WIDTH_LOG2[self.at(r - 1, c).tx as usize]
    }

    fn tx_left(&self, b: &Block, r: usize, c: usize) -> usize {
        if c == b.c {
            if c == 0 {
                return 64;
            }
            let m = self.at(r, c - 1);
            if m.skip && m.inter {
                return 4 << MI_HEIGHT_LOG2[m.size as usize];
            }
        }
        1 << TX_HEIGHT_LOG2[self.at(r, c - 1).tx as usize]
    }

    fn tx_size(&mut self, b: &mut Block) {
        let max = MAX_TX_SIZE_RECT[b.size] as usize;
        let (w, h) = (1usize << TX_WIDTH_LOG2[max], 1usize << TX_HEIGHT_LOG2[max]);
        if self.h.tx_select && b.size > 0 && b.inter && !b.skip && !b.lossless {
            for r in (b.r..b.r + b.bh4).step_by(h / 4) {
                for c in (b.c..b.c + b.bw4).step_by(w / 4) {
                    self.tx_tree(b, r, c, max, 0);
                }
            }
            return;
        }
        b.tx = if b.lossless { 0 } else { max };
        if !b.lossless && b.size > 0 && self.h.tx_select && !(b.skip && b.inter) {
            let above = match b.r {
                0 => 0,
                r => {
                    let m = self.at(r - 1, b.c);
                    if m.inter { 4 << MI_WIDTH_LOG2[m.size as usize] } else { self.tx_above(b, r, b.c) }
                }
            };
            let left = match b.c {
                0 => 0,
                c => {
                    let m = self.at(b.r, c - 1);
                    if m.inter { 4 << MI_HEIGHT_LOG2[m.size as usize] } else { self.tx_left(b, b.r, c) }
                }
            };
            let ctx = (above >= w) as usize + (left >= h) as usize;
            let (sym, cdf) = (&mut self.sym, &mut self.cdf);
            let depth = match MAX_TX_DEPTH[b.size] {
                4 => sym.sym(&mut cdf.tx64[ctx]),
                3 => sym.sym(&mut cdf.tx32[ctx]),
                2 => sym.sym(&mut cdf.tx16[ctx]),
                _ => sym.sym(&mut cdf.tx8[ctx]),
            };
            for _ in 0..depth {
                b.tx = SPLIT_TX_SIZE[b.tx] as usize;
            }
        }
        self.set_tx(b.r, b.c, b.bh4, b.bw4, b.tx);
    }

    fn set_tx(&mut self, r: usize, c: usize, h: usize, w: usize, tx: usize) {
        let stride = self.info.stride;
        for y in r..r + h {
            self.mi[y * stride + c..][..w].iter_mut().for_each(|m| m.tx = tx as u8);
        }
    }

    fn tx_tree(&mut self, b: &mut Block, r: usize, c: usize, tx: usize, depth: usize) {
        if r >= self.rows || c >= self.cols {
            return;
        }
        let (w, h) = (1usize << TX_WIDTH_LOG2[tx], 1usize << TX_HEIGHT_LOG2[tx]);
        let split = tx != 0 && depth < 2 && {
            let above = self.tx_above(b, r, c) < w;
            let left = self.tx_left(b, r, c) < h;
            let max = (b.bw4.max(b.bh4).min(16)).ilog2() as usize;
            let ctx = (TX_SIZE_SQR_UP[tx] as usize != max) as usize * 3 + (4 - max) * 6;
            self.sym.flag(&mut self.cdf.txfm_split[ctx + above as usize + left as usize])
        };
        if split {
            let sub = SPLIT_TX_SIZE[tx] as usize;
            for i in (0..h / 4).step_by((1 << TX_HEIGHT_LOG2[sub]) / 4) {
                for j in (0..w / 4).step_by((1 << TX_WIDTH_LOG2[sub]) / 4) {
                    self.tx_tree(b, r + i, c + j, sub, depth + 1);
                }
            }
        } else {
            self.set_tx(r, c, h / 4, w / 4, tx);
            b.tx = tx;
        }
    }

    // ---- copying from elsewhere in the picture

    fn read_mv(&mut self, b: &mut Block) -> Result<(), Bad> {
        let stack = self.mv_candidates(b);
        let mut mv = if stack[0] != [0; 2] { stack[0] } else { stack[1] };
        if mv == [0; 2] {
            let sb = if self.s.sb128 { 32 } else { 16 };
            mv = if b.r < sb { [0, -(sb as i32 * 4 + 256) * 8] } else { [-(sb as i32 * 32), 0] };
        }
        let (sym, cdf) = (&mut self.sym, &mut self.cdf);
        let joint = sym.sym(&mut cdf.mv_joint);
        for i in 0..2 {
            if joint & (2 >> i) == 0 {
                continue;
            }
            let minus = sym.flag(&mut cdf.mv_sign[i]);
            let class = sym.sym(&mut cdf.mv_class[i]);
            let v = if class == 0 {
                sym.sym(&mut cdf.mv_class0_bit[i])
            } else {
                (0..class).fold(2 << (class - 1), |d, j| d + ((sym.flag(&mut cdf.mv_bit[i][j]) as usize) << j))
            };
            let v = (v as i32 + 1) * 8;
            mv[i] += if minus { -v } else { v };
        }
        b.mv = mv;
        self.mv_valid(b).then_some(()).ok_or(Bad)
    }

    /// The source has to be decoded already, with the distance that the format asks for.
    fn mv_valid(&self, b: &Block) -> bool {
        let [dy, dx] = b.mv;
        if dy.abs() >= 1 << 14 || dx.abs() >= 1 << 14 || (dy | dx) & 7 != 0 {
            return false;
        }
        let (w, h) = (b.bw4 as i32 * 4, b.bh4 as i32 * 4);
        let (mut top, mut left) = (b.r as i32 * 4 + (dy >> 3), b.c as i32 * 4 + (dx >> 3));
        let (bottom, right) = (top + h, left + w);
        if b.chroma {
            left -= if w < 8 && self.s.ssx == 1 { 4 } else { 0 };
            top -= if h < 8 && self.s.ssy == 1 { 4 } else { 0 };
        }
        if top < 0 || left < 0 || bottom > self.rows as i32 * 4 || right > self.cols as i32 * 4 {
            return false;
        }
        let sb = if self.s.sb128 { 128 } else { 64 };
        let (row, col) = (b.r as i32 * 4 / sb, b.c as i32 / 16);
        let (src_row, src_col) = ((bottom - 1) / sb, (right - 1) >> 6);
        let per_row = ((self.cols as i32 - 1) >> 4) + 1;
        let gradient = 5 + self.s.sb128 as i32;
        src_row * per_row + src_col < row * per_row + col - 4
            && src_row <= row
            && src_col < col - 4 + gradient * (row - src_row)
    }

    /// The two best vectors of blocks around.
    fn mv_candidates(&self, b: &Block) -> [[i32; 2]; 2] {
        let mut s = Stack { mv: [[0; 2]; 8], weight: [0; 8], n: 0 };
        let (r, c) = (b.r as isize, b.c as isize);
        let inside = |r: isize, c: isize| r >= 0 && c >= 0 && r < self.rows as isize && c < self.cols as isize;
        let add = |s: &mut Stack, r: isize, c: isize, weight: u32| {
            let i = r as usize * self.info.stride + c as usize;
            if self.mi[i].inter {
                s.add(self.mv[i], weight);
            }
        };
        let row = |s: &mut Stack, dr: isize| {
            let end = b.bw4.min(self.cols - b.c).min(16);
            let (far, dr) = (dr < -1, if dr < -1 { dr + (r & 1) } else { dr });
            let dc = if far { 1 - (c & 1) } else { 0 };
            let mut i = 0;
            while i < end {
                let (y, x) = (r + dr, c + dc + i as isize);
                if !inside(y, x) {
                    break;
                }
                let mut len = b.bw4.min(NUM_4X4_BLOCKS_WIDE[self.at(y as usize, x as usize).size as usize] as usize);
                len = len.max(if b.bw4 >= 16 { 4 } else { 1 + far as usize });
                add(s, y, x, len as u32 * 2);
                i += len;
            }
        };
        let col = |s: &mut Stack, dc: isize| {
            let end = b.bh4.min(self.rows - b.r).min(16);
            let (far, dc) = (dc < -1, if dc < -1 { dc + (c & 1) } else { dc });
            let dr = if far { 1 - (r & 1) } else { 0 };
            let mut i = 0;
            while i < end {
                let (y, x) = (r + dr + i as isize, c + dc);
                if !inside(y, x) {
                    break;
                }
                let mut len = b.bh4.min(NUM_4X4_BLOCKS_HIGH[self.at(y as usize, x as usize).size as usize] as usize);
                len = len.max(if b.bh4 >= 16 { 4 } else { 1 + far as usize });
                add(s, y, x, len as u32 * 2);
                i += len;
            }
        };
        let point = |s: &mut Stack, y: isize, x: isize| {
            if inside(y, x) && self.at(y as usize, x as usize).size != 255 {
                add(s, y, x, 4);
            }
        };
        row(&mut s, -1);
        col(&mut s, -1);
        if b.bw4.max(b.bh4) <= 16 {
            point(&mut s, r - 1, c + b.bw4 as isize);
        }
        let nearest = s.n;
        s.weight[..nearest].iter_mut().for_each(|w| *w += 640);
        point(&mut s, r - 1, c - 1);
        row(&mut s, -3);
        col(&mut s, -3);
        if b.bh4 > 1 {
            row(&mut s, -5);
        }
        if b.bw4 > 1 {
            col(&mut s, -5);
        }
        s.sort(0, nearest);
        s.sort(nearest, s.n);
        // no vector may lead far outside the picture
        let (y, x) = ((b.r + self.r0) as i32 * 32, (b.c + self.c0) as i32 * 32);
        let (bh, bw) = (b.bh4 as i32 * 32, b.bw4 as i32 * 32);
        let (rows, cols) = (self.h.rows as i32 * 32, self.h.cols as i32 * 32);
        for mv in &mut s.mv[..s.n] {
            mv[0] = mv[0].clamp(-y - 128 - bh, rows - y + 128);
            mv[1] = mv[1].clamp(-x - 128 - bw, cols - x + 128);
        }
        [s.mv[0], s.mv[1]]
    }

    fn copy_block(&mut self, b: &Block) -> Result<(), Bad> {
        for p in 0..if b.chroma { 3 } else { 1 } {
            let (sx, sy) = self.ss(p);
            let size = SUBSAMPLED_SIZE[b.size][sx][sy] as usize;
            let (w, h) = (4 * NUM_4X4_BLOCKS_WIDE[size] as usize, 4 * NUM_4X4_BLOCKS_HIGH[size] as usize);
            let (x, y) = ((b.c >> sx) * 4, (b.r >> sy) * 4);
            // in halves of a sample
            let (dy, dx) = ((b.mv[0] >> 2 >> sy) as isize, (b.mv[1] >> 2 >> sx) as isize);
            let (half_y, half_x) = ((dy & 1) as usize, (dx & 1) as usize);
            let (from_y, from_x) = (y as isize + (dy >> 1), x as isize + (dx >> 1));
            if from_x < 0 || from_y < 0 {
                return Err(Bad);
            }
            let (from_y, from_x) = (from_y as usize, from_x as usize);
            let (last_x, last_y) = ((self.cols * 4 >> sx) - 1, (self.rows * 4 >> sy) - 1);
            let Plane { d, stride } = &mut self.px[p];
            for i in 0..h {
                let a = (from_y + i).min(last_y) * *stride;
                let to = (y + i) * *stride + x;
                if half_x | half_y == 0 && from_x + w <= last_x + 1 {
                    d.copy_within(a + from_x..a + from_x + w, to);
                    continue;
                }
                let e = (from_y + i + half_y).min(last_y) * *stride;
                for j in 0..w {
                    let (l, r) = ((from_x + j).min(last_x), (from_x + j + half_x).min(last_x));
                    let sum = d[a + l] as u32 + d[a + r] as u32 + d[e + l] as u32 + d[e + r] as u32;
                    d[to + j] = ((sum + 2) >> 2) as u16;
                }
            }
        }
        Ok(())
    }

    // ---- prediction and coefficients

    fn residual(&mut self, b: &Block) {
        let (w16, h16) = ((b.bw4 / 16).max(1), (b.bh4 / 16).max(1));
        let chunk = if w16 > 1 || h16 > 1 { 12 } else { b.size };
        for cy in 0..h16 {
            for cx in 0..w16 {
                for p in 0..if b.chroma { 3 } else { 1 } {
                    let (sx, sy) = self.ss(p);
                    let tx = match (b.lossless, p) {
                        (true, _) => 0,
                        (_, 0) => b.tx,
                        _ => match MAX_TX_SIZE_RECT[SUBSAMPLED_SIZE[b.size][sx][sy] as usize] as usize {
                            4 | 11 | 12 => 3,
                            17 => 9,
                            18 => 10,
                            t => t,
                        },
                    };
                    let size = SUBSAMPLED_SIZE[chunk][sx][sy] as usize;
                    let (w4, h4) = (NUM_4X4_BLOCKS_WIDE[size] as usize, NUM_4X4_BLOCKS_HIGH[size] as usize);
                    let (x, y) = ((cx << 4) >> sx, (cy << 4) >> sy);
                    if b.inter && !b.lossless && p == 0 {
                        self.residual_tree(b, b.c + x, b.r + y, w4, h4);
                        continue;
                    }
                    for i in (0..h4).step_by((1 << TX_HEIGHT_LOG2[tx]) / 4) {
                        for j in (0..w4).step_by((1 << TX_WIDTH_LOG2[tx]) / 4) {
                            self.transform_block(b, p, tx, x + j, y + i);
                        }
                    }
                }
            }
        }
    }

    fn residual_tree(&mut self, b: &Block, x: usize, y: usize, w: usize, h: usize) {
        if x >= self.cols || y >= self.rows {
            return;
        }
        let tx = self.at(y, x).tx as usize;
        let (tw, th) = ((1 << TX_WIDTH_LOG2[tx]) / 4, (1 << TX_HEIGHT_LOG2[tx]) / 4);
        if w <= tw && h <= th {
            let (lw, lh) = (w.ilog2() as u8 + 2, h.ilog2() as u8 + 2);
            let tx = (0..19).find(|&t| TX_WIDTH_LOG2[t] == lw && TX_HEIGHT_LOG2[t] == lh).unwrap();
            self.transform_block(b, 0, tx, x - b.c, y - b.r);
        } else if w > h {
            self.residual_tree(b, x, y, w / 2, h);
            self.residual_tree(b, x + w / 2, y, w / 2, h);
        } else if w < h {
            self.residual_tree(b, x, y, w, h / 2);
            self.residual_tree(b, x, y + h / 2, w, h / 2);
        } else {
            self.residual_tree(b, x, y, w / 2, h / 2);
            self.residual_tree(b, x + w / 2, y, w / 2, h / 2);
            self.residual_tree(b, x, y + h / 2, w / 2, h / 2);
            self.residual_tree(b, x + w / 2, y + h / 2, w / 2, h / 2);
        }
    }

    /// `x` and `y` count from the corner of the block, in units of 4 samples of the plane.
    fn transform_block(&mut self, b: &Block, p: usize, tx: usize, x: usize, y: usize) {
        let (sx, sy) = self.ss(p);
        let (x4, y4) = ((b.c >> sx) + x, (b.r >> sy) + y);
        let (cols, rows) = (self.cols >> sx, self.rows >> sy);
        if x4 >= cols || y4 >= rows {
            return;
        }
        let (lw, lh) = (TX_WIDTH_LOG2[tx] as usize, TX_HEIGHT_LOG2[tx] as usize);
        let (w4, h4) = ((1 << lw) / 4, (1 << lh) / 4);
        let sb = if self.s.sb128 { 31 } else { 15 };
        let (dx, dy) = ((x4 << sx & sb) >> sx, (y4 << sy & sb) >> sy);
        let (px, py) = (x4 * 4, y4 * 4);
        let kind = (p > 0) as usize;
        if !b.inter {
            if b.pal[kind] > 0 {
                let (pal, map) = (&self.pal[p], &self.maps[kind]);
                let Plane { d, stride } = &mut self.px[p];
                for i in 0..1 << lh {
                    let from = &map[(y * 4 + i) * 64 + x * 4..][..1 << lw];
                    for (o, &m) in d[(py + i) * *stride + px..].iter_mut().zip(from) {
                        *o = pal[m as usize & 7];
                    }
                }
            } else {
                let mode = if p == 0 { b.ymode } else { b.uvmode };
                let job = pred::Job {
                    x: px,
                    y: py,
                    lw,
                    lh,
                    left: b.left[kind] || x > 0,
                    up: b.up[kind] || y > 0,
                    up_right: self.done[p][dy][dx + w4 + 1],
                    down_left: self.done[p][dy + h4 + 1][dx],
                    mode: if mode == CFL { DC } else { mode },
                    angle: b.angle[kind],
                    filter: if p == 0 { b.filter } else { None },
                    end_x: cols * 4,
                    end_y: rows * 4,
                    edge_filter: self.s.edge_filter,
                    smooth: self.s.edge_filter && (V..=D67).contains(&mode) && self.smooth_around(b, kind),
                    depth: self.s.depth,
                };
                pred::predict(&mut self.px[p], &job, &mut self.edges);
                if mode == CFL {
                    let (luma, chroma) = self.px.split_at_mut(1);
                    let (ss, end) = ((sx, sy), self.luma_end);
                    pred::from_luma(&mut chroma[p - 1], &luma[0], (px, py), (lw, lh), ss, end, b.cfl[p - 1], self.s.depth);
                }
            }
            if p == 0 {
                self.luma_end = [px + (4 * w4), py + (4 * h4)];
            }
        }
        if !b.skip {
            let (eob, kind) = self.coefficients(b, p, tx, x4, y4);
            if eob > 0 {
                let Plane { d, stride } = &mut self.px[p];
                let (at, stride) = (py * *stride + px, *stride);
                tx::add(&mut self.coef, eob, tx, kind, b.lossless, self.s.depth, &mut d[at..], stride, &mut self.tmp);
            }
        }
        let stride = self.info.stride;
        for i in 0..h4 {
            self.done[p][dy + i + 1][dx + 1..dx + 1 + w4].fill(true);
            if p < 2 {
                self.info.tx[p][(y4 + i) * stride + x4..][..w4].fill(tx as u8);
            }
        }
    }

    /// Whether a neighbour is predicted by one of the smooth modes.
    fn smooth_around(&self, b: &Block, kind: usize) -> bool {
        let smooth = |r: usize, c: usize| {
            let m = self.at(r, c);
            (SMOOTH..=SMOOTH_H).contains(if kind == 0 { &m.ymode } else { &m.uvmode })
        };
        let (sx, sy) = if kind == 0 { (0, 0) } else { (self.s.ssx, self.s.ssy) };
        b.up[kind] && smooth(b.r - 1 - (sy & b.r), b.c + (sx & !b.c))
            || b.left[kind] && smooth(b.r + (sy & !b.r), b.c - 1 - (sx & b.c))
    }

    fn tx_type(&mut self, b: &Block, p: usize, tx: usize, x4: usize, y4: usize) -> u8 {
        let (sqr, up) = (TX_SIZE_SQR[tx] as usize, TX_SIZE_SQR_UP[tx] as usize);
        // 0 only the plain DCT, otherwise number of the set
        let set = match (b.inter, up) {
            (_, 4..) => 0,
            (true, u) if self.h.reduced_tx || u == 3 => 3,
            (true, _) => 1 + (sqr == 2) as usize,
            (false, 3) => 0,
            (false, _) => 1 + (self.h.reduced_tx || sqr == 2) as usize,
        };
        if p > 0 {
            if b.lossless || up > 3 {
                return 0;
            }
            let t = if b.inter {
                let (r, c) = ((y4 << self.s.ssy).max(b.r), (x4 << self.s.ssx).max(b.c));
                self.tx_types[r & 31][c & 31]
            } else {
                MODE_TO_TXFM[b.uvmode as usize]
            };
            let allowed = match (b.inter, set) {
                (_, 0) => t == 0,
                (true, 1) => true,
                (true, 2) => t < 12,
                (true, _) => t == 0 || t == IDTX,
                (false, 1) => t < 4 || (9..12).contains(&t),
                (false, _) => t < 4 || t == IDTX,
            };
            return if allowed { t } else { 0 };
        }
        let mut t = 0;
        if set > 0 && self.h.q_index(b.seg, self.h.base_q) > 0 {
            let (sym, cdf) = (&mut self.sym, &mut self.cdf);
            t = if b.inter {
                match set {
                    1 => INTER_SET1[sym.sym(&mut cdf.inter_tx1[sqr])],
                    2 => INTER_SET2[sym.sym(&mut cdf.inter_tx2)],
                    _ => [IDTX, 0][sym.sym(&mut cdf.inter_tx3[sqr])],
                }
            } else {
                // recursive filters behave like these directions
                let mode = b.filter.map_or(b.ymode as usize, |f| [0, 1, 2, 6, 0][f]);
                match set {
                    1 => INTRA_SET1[sym.sym(&mut cdf.intra_tx1[sqr][mode])],
                    _ => INTRA_SET2[sym.sym(&mut cdf.intra_tx2[sqr][mode])],
                }
            };
        }
        self.set_tx_type(tx, x4, y4, t);
        if b.lossless { 0 } else { t }
    }

    fn set_tx_type(&mut self, tx: usize, x4: usize, y4: usize, t: u8) {
        if self.h.intrabc {
            let (w4, h4) = ((1 << TX_WIDTH_LOG2[tx]) / 4, (1 << TX_HEIGHT_LOG2[tx]) / 4);
            for row in &mut self.tx_types[y4 & 31..(y4 & 31) + h4] {
                row[x4 & 31..(x4 & 31) + w4].fill(t);
            }
        }
    }

    /// Reads and scales the coefficients of a transform block. Returns the number of them and the kind of transform.
    fn coefficients(&mut self, b: &Block, p: usize, tx: usize, x4: usize, y4: usize) -> (usize, u8) {
        let (lw, lh) = (TX_WIDTH_LOG2[tx] as usize, TX_HEIGHT_LOG2[tx] as usize);
        let (w4, h4) = ((1usize << lw) / 4, (1usize << lh) / 4);
        let (sx, sy) = self.ss(p);
        let size_ctx = (TX_SIZE_SQR[tx] as usize + TX_SIZE_SQR_UP[tx] as usize + 1) >> 1;
        let kind = (p > 0) as usize;
        let ly = y4 & (31 >> sy);
        let seen_w = w4.min((self.cols >> sx) - x4);
        let seen_h = h4.min((self.rows >> sy) - y4);

        // nothing at all?
        let (mut top, mut side, mut dc_sum) = (0u8, 0u8, 0i32);
        const SIGN: [i32; 3] = [0, -1, 1];
        for v in &self.above[p][x4..x4 + seen_w] {
            top = if p == 0 { top.max(v[0]) } else { top | v[0] | v[1] };
            dc_sum += SIGN[v[1] as usize];
        }
        for v in &self.left[p][ly..ly + seen_h] {
            side = if p == 0 { side.max(v[0]) } else { side | v[0] | v[1] };
            dc_sum += SIGN[v[1] as usize];
        }
        let plane_size = SUBSAMPLED_SIZE[b.size][sx][sy] as usize;
        let (bw4, bh4) = (NUM_4X4_BLOCKS_WIDE[plane_size] as usize, NUM_4X4_BLOCKS_HIGH[plane_size] as usize);
        let ctx = if p > 0 {
            7 + (top != 0) as usize + (side != 0) as usize + if bw4 * bh4 > w4 * h4 { 3 } else { 0 }
        } else if bw4 == w4 && bh4 == h4 {
            0
        } else {
            let (lo, hi) = (top.min(side), top.max(side));
            match () {
                _ if hi == 0 => 1,
                _ if lo == 0 => 2 + (hi > 3) as usize,
                _ if hi <= 3 => 4,
                _ if lo <= 3 => 5,
                _ => 6,
            }
        };
        if self.sym.flag(&mut self.cdf.txb_skip[size_ctx][ctx]) {
            if p == 0 {
                self.set_tx_type(tx, x4, y4, 0);
            }
            self.above[p][x4..x4 + w4].fill([0; 2]);
            self.left[p][ly..ly + h4].fill([0; 2]);
            return (0, 0);
        }
        let tx_type = self.tx_type(b, p, tx, x4, y4);
        // 0 both directions, 1 only rows, 2 only columns
        let class = match tx_type {
            10 | 12 | 14 => 2,
            11 | 13 | 15 => 1,
            _ => 0,
        };
        let scan = scan(tx, class);
        let (sym, cdf) = (&mut self.sym, &mut self.cdf);

        // position of the last one
        let one_way = (class != 0) as usize;
        let pt = match lw.min(5) + lh.min(5) - 4 {
            0 => sym.sym(&mut cdf.eob16[kind][one_way]),
            1 => sym.sym(&mut cdf.eob32[kind][one_way]),
            2 => sym.sym(&mut cdf.eob64[kind][one_way]),
            3 => sym.sym(&mut cdf.eob128[kind][one_way]),
            4 => sym.sym(&mut cdf.eob256[kind][one_way]),
            5 => sym.sym(&mut cdf.eob512[kind]),
            _ => sym.sym(&mut cdf.eob1024[kind]),
        };
        let eob = if pt < 2 {
            pt + 1
        } else {
            let n = pt as u32 - 1;
            let mut v = (1 << n) + 1;
            if sym.flag(&mut cdf.eob_extra[size_ctx][kind][pt - 2]) {
                v += 1 << (n - 1);
            }
            v + sym.bits(n - 1) as usize
        };

        // sizes of the coefficients, from the last one; levels have a border so that neighbours always exist
        let bwl = lw.min(5);
        let (tw, th) = (1usize << bwl, 1usize << lh.min(5));
        let stride = tw + 4;
        let levels = &mut self.levels[..];
        levels[..stride * (th + 4)].fill(0);
        let base = &mut cdf.base[size_ctx][kind];
        let br = &mut cdf.br[size_ctx.min(3)][kind];
        let offsets = &COEFF_BASE_CTX_OFFSET[tx];
        for c in (0..eob).rev() {
            let pos = scan[c] as usize;
            let (row, col) = (pos >> bwl, pos & (tw - 1));
            let at = row * stride + col;
            let near: &[u8; 4 * 36 + 1] = levels[at..].first_chunk().unwrap_or_else(|| unreachable());
            let l = |dy: usize, dx: usize| near[dy * stride + dx] as usize;
            // sums for the first and for the further symbols
            let n = [l(0, 1), l(1, 0)];
            let m = match class {
                0 => [l(1, 1), l(0, 2), l(2, 0)],
                1 => [l(0, 2), l(0, 3), l(0, 4)],
                _ => [l(2, 0), l(3, 0), l(4, 0)],
            };
            let mut level = if c == eob - 1 {
                let ctx = match () {
                    _ if c == 0 => 0,
                    _ if c <= tw * th / 8 => 1,
                    _ if c <= tw * th / 4 => 2,
                    _ => 3,
                };
                sym.sym(&mut cdf.base_eob[size_ctx][kind][ctx]) + 1
            } else {
                let mag = n[0].min(3) + n[1].min(3) + m[0].min(3) + m[1].min(3) + m[2].min(3);
                let ctx = ((mag + 1) >> 1).min(4);
                let ctx = match class {
                    0 if pos == 0 => 0,
                    0 => ctx + offsets[row.min(4)][col.min(4)] as usize,
                    1 => ctx + 26 + 5 * col.min(2),
                    _ => ctx + 26 + 5 * row.min(2),
                };
                sym.sym(&mut base[ctx])
            };
            if level > 2 {
                let mag = ((n[0] + n[1] + m[0] + 1) >> 1).min(6);
                let ctx = mag
                    + match class {
                        _ if pos == 0 => 0,
                        0 if row < 2 && col < 2 => 7,
                        1 if col == 0 => 7,
                        2 if row == 0 => 7,
                        _ => 14,
                    };
                for _ in 0..4 {
                    let v = sym.sym(&mut br[ctx]);
                    level += v;
                    if v < 3 {
                        break;
                    }
                }
            }
            levels[at] = level as u8;
        }

        // signs, the rest of the big ones, and scaling
        let depth = self.s.depth;
        let max = (1i64 << (7 + depth)) - 1;
        let shift = match tx {
            3 | 9 | 10 | 17 | 18 => 1,
            4 | 11 | 12 => 2,
            _ => 0,
        };
        let matrix = match self.h.qm[p] {
            15 => None,
            _ if b.lossless || tx_type >= IDTX => None,
            q => Some(&QM[(q * 2 + kind) * 3344 + QM_OFFSET[tx] as usize..][..tw * th]),
        };
        let (mut sum, mut dc) = (0usize, 0);
        for (c, &pos) in scan[..eob].iter().enumerate() {
            let pos = pos as usize;
            let mut level = levels[(pos >> bwl) * stride + (pos & (tw - 1))] as u64;
            if level == 0 {
                continue;
            }
            let minus = if c == 0 {
                let ctx = match dc_sum {
                    0 => 0,
                    ..0 => 1,
                    _ => 2,
                };
                sym.flag(&mut cdf.dc_sign[kind][ctx])
            } else {
                sym.bit() != 0
            };
            if level > 14 {
                let mut n = 0;
                while n < 32 && sym.bit() == 0 {
                    n += 1;
                }
                level = (0..n).fold(1u64, |x, _| x << 1 | sym.bit() as u64) + 14;
            }
            level &= 0xfffff;
            if pos == 0 && level > 0 {
                dc = 2 - minus as u8;
            }
            sum = sum.saturating_add(level as usize);
            let mut q = b.q[p][(pos != 0) as usize] as u64;
            if let Some(m) = matrix {
                q = (q * m[pos] as u64 + 16) >> 5;
            }
            let v = ((level * q & 0xffffff) >> shift) as i64;
            self.coef[pos] = if minus { (-v).max(-max - 1) } else { v.min(max) } as i32;
        }
        let ctx = [sum.min(63) as u8, dc];
        self.above[p][x4..x4 + w4].fill(ctx);
        self.left[p][ly..ly + h4].fill(ctx);
        (eob, tx_type)
    }
}

static QM: &[u8; 15 * 2 * 3344] = include_bytes!("qm.bin");

#[cold]
fn unreachable() -> ! {
    unreachable!()
}

struct Stack {
    mv: [[i32; 2]; 8],
    weight: [u32; 8],
    n: usize,
}

impl Stack {
    fn add(&mut self, mv: [i32; 2], weight: u32) {
        if let Some(i) = self.mv[..self.n].iter().position(|m| *m == mv) {
            self.weight[i] += weight;
        } else if self.n < 8 {
            self.mv[self.n] = mv;
            self.weight[self.n] = weight;
            self.n += 1;
        }
    }

    /// Heaviest first, equal ones stay in their order.
    fn sort(&mut self, from: usize, to: usize) {
        for i in from + 1..to {
            for j in (from + 1..=i).rev() {
                if self.weight[j - 1] < self.weight[j] {
                    self.weight.swap(j - 1, j);
                    self.mv.swap(j - 1, j);
                }
            }
        }
    }
}

/// The `n`-th colour when those in `first` come first and the others follow by their numbers.
fn nth_color(first: [u8; 3], n: u8) -> u8 {
    let known = first.iter().take_while(|&&c| c != 255).count();
    if (n as usize) < known {
        return first[n as usize];
    }
    let mut left = n as usize - known;
    for c in 0..8 {
        if !first.contains(&c) {
            if left == 0 {
                return c;
            }
            left -= 1;
        }
    }
    0
}

/// A number from `lo` to `hi` - 1, coded by its distance from `near`.
fn near(sym: &mut Sym, lo: i32, hi: i32, k: u32, near: i32) -> i32 {
    let (n, r) = (hi - lo, near - lo);
    let (mut i, mut from) = (0, 0);
    let v = loop {
        let bits = if i == 0 { k } else { k + i - 1 };
        let size = 1 << bits;
        if n <= from + 3 * size {
            break sym.uniform((n - from) as u32) as i32 + from;
        }
        if sym.bit() == 0 {
            break sym.bits(bits) as i32 + from;
        }
        i += 1;
        from += size;
    };
    let around = |r: i32, v: i32| match v {
        _ if v > 2 * r => v,
        _ if v & 1 != 0 => r - ((v + 1) >> 1),
        _ => r + (v >> 1),
    };
    lo + if r * 2 <= n { around(r, v) } else { n - 1 - around(n - 1 - r, v) }
}

/// Order of the coefficients; `class` 1 has only rows, 2 only columns.
fn scan(tx: usize, class: usize) -> &'static [u16] {
    match (tx, class) {
        (0, 0) => &SCAN_4X4,
        (0, 1) => &MCOL_4X4,
        (0, _) => &MROW_4X4,
        (1, 0) => &SCAN_8X8,
        (1, 1) => &MCOL_8X8,
        (1, _) => &MROW_8X8,
        (2, 0) => &SCAN_16X16,
        (2, 1) => &MCOL_16X16,
        (2, _) => &MROW_16X16,
        (5, 0) => &SCAN_4X8,
        (5, 1) => &MCOL_4X8,
        (5, _) => &MROW_4X8,
        (6, 0) => &SCAN_8X4,
        (6, 1) => &MCOL_8X4,
        (6, _) => &MROW_8X4,
        (7, 0) => &SCAN_8X16,
        (7, 1) => &MCOL_8X16,
        (7, _) => &MROW_8X16,
        (8, 0) => &SCAN_16X8,
        (8, 1) => &MCOL_16X8,
        (8, _) => &MROW_16X8,
        (9 | 17, _) => &SCAN_16X32,
        (10 | 18, _) => &SCAN_32X16,
        (13, 0) => &SCAN_4X16,
        (13, 1) => &MCOL_4X16,
        (13, _) => &MROW_4X16,
        (14, 0) => &SCAN_16X4,
        (14, 1) => &MCOL_16X4,
        (14, _) => &MROW_16X4,
        (15, _) => &SCAN_8X32,
        (16, _) => &SCAN_32X8,
        _ => &SCAN_32X32,
    }
}
