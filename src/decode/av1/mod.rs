//! Own decoder of AV1 still pictures, written from the AV1 bitstream specification. It decodes every kind of
//! picture that stands alone (8, 10 and 12 bits, all colour samplings); video frames that need others it refuses.

mod block;
mod filter;
mod grain;
mod header;
mod pred;
mod sym;
mod tab;
mod tx;

use block::{Info, Plane, Tile, Unit};
use filter::units as lr_units;
use header::{Bits, Hdr, Seq};

/// Defines a function that runs with AVX2 when the processor has it: the same code, compiled twice.
macro_rules! fast {
    ($(#[$m:meta])* $v:vis fn $name:ident($($a:ident: $t:ty),* $(,)?) -> $r:ty $body:block) => {
        $(#[$m])*
        $v fn $name($($a: $t),*) -> $r {
            #[inline(always)]
            fn plain($($a: $t),*) -> $r $body
            #[cfg(target_arch = "x86_64")]
            if is_x86_feature_detected!("avx2") {
                #[target_feature(enable = "avx2")]
                unsafe fn wide($($a: $t),*) -> $r {
                    plain($($a),*)
                }
                // SAFETY: the processor has AVX2, nothing else is unsafe about it
                return unsafe { wide($($a),*) };
            }
            plain($($a),*)
        }
    };
}
use fast;

pub struct Frame {
    pub w: usize,
    pub h: usize,
    pub depth: u32,
    pub mono: bool,
    /// 1 where the colour planes have half the size.
    pub ssx: usize,
    pub ssy: usize,
    pub matrix: u32,
    pub full: bool,
    /// Quantizer index, 0 is the best quality.
    pub q: u32,
    px: [Plane; 3],
}

impl Frame {
    /// Samples of a plane without gaps between rows; empty for colours of a grey picture.
    pub fn take(&mut self, p: usize) -> Vec<u16> {
        let Plane { mut d, stride } = std::mem::take(&mut self.px[p]);
        let (w, h) = match p {
            0 => (self.w, self.h),
            _ if self.mono => return vec![],
            _ => ((self.w + self.ssx) >> self.ssx, (self.h + self.ssy) >> self.ssy),
        };
        if stride != w {
            for y in 1..h {
                d.copy_within(y * stride..y * stride + w, y * w);
            }
        }
        d.truncate(w * h);
        d
    }
}

/// Decodes the picture in `data`; of several (layers) the last that can be decoded alone.
pub fn decode(data: &[u8]) -> Option<Frame> {
    let mut seq: Option<Seq> = None;
    let mut hdr: Option<Hdr> = None;
    let mut tiles: Vec<Option<&[u8]>> = vec![];
    let mut best = None;
    let mut at = data;
    while let Some(&head) = at.first() {
        let extension = head >> 2 & 1 != 0;
        let mut from = 1 + extension as usize;
        let layer = if extension { *at.get(1)? as u32 } else { 0 };
        let (temporal, spatial) = (layer >> 5, layer >> 3 & 3);
        let mut len = at.len().checked_sub(from)?;
        if head >> 1 & 1 != 0 {
            let mut n = 0u64;
            for i in 0.. {
                let b = *at.get(from)?;
                from += 1;
                n |= (b as u64 & 127) << (7 * i);
                if b < 128 {
                    break;
                }
                if i == 7 {
                    return best;
                }
            }
            len = usize::try_from(n).ok()?;
        }
        // of a file that is cut off, what there is
        let end = from.saturating_add(len).min(at.len());
        let body = &at[from.min(end)..end];
        at = &at[end..];
        let kind = head >> 3 & 15;
        let wanted = seq.as_ref().map_or(0, |s| s.layers());
        if kind != 1 && extension && wanted != 0 && (wanted >> temporal & 1 == 0 || wanted >> (spatial + 8) & 1 == 0) {
            continue;
        }
        let mut group = body;
        match kind {
            1 => seq = Some(Seq::read(body)?),
            // frame header, alone or with tiles
            3 | 6 if hdr.is_none() => {
                let b = &mut Bits::new(body);
                let Some(h) = Hdr::read(seq.as_ref()?, b, temporal, spatial) else {
                    return best;
                };
                if h.full_w as u64 * h.h as u64 > super::max_pixels() {
                    return None;
                }
                group = &body[b.byte().min(body.len())..];
                tiles = vec![None; (h.tile_rows.len() - 1) * (h.tile_cols.len() - 1)];
                hdr = Some(h);
            }
            _ => {}
        }
        let (Some(s), Some(h)) = (&seq, &hdr) else { continue };
        if kind != 4 && kind != 6 {
            continue;
        }
        let b = &mut Bits::new(group);
        let (first, last) = h.tile_group(b);
        let mut d = group.get(b.byte()..)?;
        for i in first..=last {
            let mut size = d.len();
            if i < last {
                let (n, rest) = d.split_at_checked(h.tile_size_bytes)?;
                size = n.iter().rev().fold(0, |v, &b| v << 8 | b as usize) + 1;
                d = rest;
            }
            *tiles.get_mut(i)? = Some(d.get(..size)?);
            d = &d[size..];
        }
        if last + 1 == tiles.len() {
            best = Some(frame(s, h, &tiles)?);
            hdr = None;
        }
    }
    best
}

fn frame(s: &Seq, h: &Hdr, data: &[Option<&[u8]>]) -> Option<Frame> {
    let ss = (s.ssx, s.ssy);
    // decoding takes longer than the simple work that the rule for threads is made for
    let threads = super::threads_for(h.full_w * h.h * 3, 16);
    let cols = h.tile_cols.len() - 1;
    let one = |i: usize| -> Option<Tile> {
        let mut t = Tile::new(s, h, data[i]?, i / cols, i % cols)?;
        t.decode().ok()?;
        Some(t)
    };
    let sb = if s.sb128 { 32 } else { 16 };
    let stride = h.cols.next_multiple_of(sb);
    let rows = h.rows.next_multiple_of(sb);
    let mut units: [Vec<Unit>; 3] = std::array::from_fn(|p| {
        let (r, c) = if p == 0 { lr_units(h, 0, 0, 0) } else { lr_units(h, p, s.ssx, s.ssy) };
        vec![Unit::default(); if h.lr[p] == header::Restore::None { 0 } else { r * c }]
    });
    let (mut px, info);
    if data.len() == 1 {
        let mut t = one(0)?;
        for (p, i, u) in t.units.drain(..) {
            units[p][i] = u;
        }
        (px, info) = (t.px, t.info);
    } else {
        // tiles do not depend on each other; each is put to its place and freed as soon as it is done
        let mut all = Info {
            stride,
            skip: vec![false; stride * rows],
            level: vec![[0; 4]; stride * rows],
            tx: [vec![0; stride * rows], vec![0; stride * rows]],
            cdef: vec![-1; stride.div_ceil(16) * rows.div_ceil(16)],
        };
        px = Default::default();
        for (p, o) in px.iter_mut().enumerate().take(if s.mono { 1 } else { 3 }) {
            let (sx, sy) = if p == 0 { (0, 0) } else { ss };
            *o = Plane { d: super::zeroed(stride * rows * 16 >> (sx + sy))?, stride: stride * 4 >> sx };
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let failed = std::sync::atomic::AtomicBool::new(false);
        let place = std::sync::Mutex::new((&mut px, &mut all, &mut units));
        let work = || loop {
            use std::sync::atomic::Ordering::Relaxed;
            let i = next.fetch_add(1, Relaxed);
            if i >= data.len() || failed.load(Relaxed) {
                return;
            }
            let Some(t) = one(i) else {
                failed.store(true, Relaxed);
                return;
            };
            let Ok(mut to) = place.lock() else { return };
            let (px, all, units) = &mut *to;
            for (p, (o, f)) in px.iter_mut().zip(&t.px).enumerate() {
                let (sx, sy) = if p == 0 { (0, 0) } else { ss };
                if f.stride > 0 {
                    let n = f.stride.min(o.stride - (t.c0 * 4 >> sx));
                    for (o, f) in o.d.chunks_mut(o.stride).skip(t.r0 * 4 >> sy).zip(f.d.chunks(f.stride)) {
                        o[t.c0 * 4 >> sx..][..n].copy_from_slice(&f[..n]);
                    }
                }
            }
            let from = &t.info;
            let n = from.stride;
            for r in 0..from.skip.len() / n {
                let to = (t.r0 + r) * stride + t.c0..(t.r0 + r) * stride + t.c0 + n;
                let f = r * n..(r + 1) * n;
                all.skip[to.clone()].copy_from_slice(&from.skip[f.clone()]);
                all.level[to].copy_from_slice(&from.level[f.clone()]);
                for p in 0..if s.mono { 1 } else { 2 } {
                    let (sx, sy) = if p == 0 { (0, 0) } else { ss };
                    if r < from.skip.len() / n >> sy {
                        let to = ((t.r0 >> sy) + r) * stride + (t.c0 >> sx);
                        all.tx[p][to..to + (n >> sx)].copy_from_slice(&from.tx[p][f.start..f.start + (n >> sx)]);
                    }
                }
            }
            let (n, to) = (n.div_ceil(16), stride.div_ceil(16));
            for (r, f) in from.cdef.chunks(n).enumerate() {
                all.cdef[(t.r0 / 16 + r) * to + t.c0 / 16..][..n].copy_from_slice(f);
            }
            for &(p, i, u) in &t.units {
                units[p][i] = u;
            }
        };
        std::thread::scope(|sc| {
            for _ in 1..threads.min(data.len()) {
                sc.spawn(work);
            }
            work();
        });
        if failed.into_inner() {
            return None;
        }
        info = all;
    }

    filter::deblock(&mut px, &info, h, ss, s.depth, threads);
    let mut done = filter::cdef(&px, &info, h, ss, s.depth, threads);
    let restore = h.lr != [header::Restore::None; 3];
    if h.denom != 8 {
        if restore || done.is_none() {
            filter::widen(&mut px, h, ss, s.depth, threads)?;
        }
        if let Some(d) = &mut done {
            filter::widen(d, h, ss, s.depth, threads)?;
        }
    }
    if restore {
        let d = done.get_or_insert_with(|| px.clone());
        filter::restore(d, &px, &units, h, ss, s.depth, threads)?;
    }
    let mut f = Frame {
        w: h.full_w,
        h: h.h,
        depth: s.depth,
        mono: s.mono,
        ssx: s.ssx,
        ssy: s.ssy,
        matrix: s.matrix,
        full: s.full,
        q: h.base_q as u32,
        px: done.unwrap_or(px),
    };
    if let Some(g) = &h.grain {
        grain::apply(&mut f, g);
    }
    Some(f)
}

#[cfg(test)]
mod tests {
    /// Small generated pictures (gradients, shapes, stripes, noise) made with various settings of the encoder
    /// aomenc. The sums are of the planes that dav1d decodes.
    #[test]
    fn samples() {
        let sums = [
            0x8c3773cbfbe913bd, 0x3f6c417fdd0c1af7, 0xaec93c28f4376764, 0x4b64cb8b5739794f,
            0x6426cd9dfb0aa89a, 0xd4bf6385c759a987, 0xa0b8218a33acc7a7, 0xa351679d30aaa899,
            0x5de28e4a552a2001, 0xce138b502a23c802, 0x760fb356f1a8712e,
        ];
        for (i, want) in sums.into_iter().enumerate() {
            let p = format!("{}/src/decode/av1/samples/{i:02}.obu", env!("CARGO_MANIFEST_DIR"));
            let mut f = super::decode(&std::fs::read(p).unwrap()).unwrap();
            let all = (0..3).flat_map(|p| f.take(p));
            let sum = all.fold(0xcbf29ce484222325u64, |h, v| (h ^ v as u64).wrapping_mul(0x100000001b3));
            assert_eq!(sum, want, "sample {i}: {sum:#x}");
        }
    }
}
