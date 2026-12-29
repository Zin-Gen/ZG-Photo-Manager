// Animation shared by GIF, animated WebP and APNG. Frames stay compressed and are composited on demand
// (disposal and blending as the formats define them), so a long animation never sits decoded in memory.
use super::{gif, png, webp, Image};

pub enum Src {
    /// GIF frame: LZW data with its palette.
    Gif { interlaced: bool, palette: Vec<u8>, transp: Option<u8>, min_code: u8, data: Vec<u8> },
    /// A complete small PNG or WebP file built from the frame's chunks.
    Png(Vec<u8>),
    Webp(Vec<u8>),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Dispose {
    None,
    Clear,
    Previous,
}

pub struct Frame {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub delay_ms: u32,
    pub dispose: Dispose,
    /// true: alpha-blend over the canvas; false: replace the area.
    pub blend: bool,
    pub src: Src,
}

/// Largest canvas that is played as an animation (a larger one, usually a damaged header, shows its first frame).
pub const MAX_ANIM_PIXELS: u64 = 1 << 26;

pub fn playable(w: usize, h: usize) -> bool {
    (w as u64) * (h as u64) <= MAX_ANIM_PIXELS
}

pub struct Anim {
    pub w: usize,
    pub h: usize,
    pub frames: Vec<Frame>,
    canvas: Image,
    saved: Vec<u8>,
    cur: usize, // frame on the canvas (usize::MAX = none)
    /// Canvas states kept while playing (frame, canvas, saved), so going back does not start from frame 0.
    keys: Vec<(usize, Vec<u8>, Vec<u8>)>,
    key_every: usize,
}

/// Memory for the kept canvas states of one animation.
const KEYS_BYTES: usize = 64 << 20;

impl Anim {
    pub fn new(w: usize, h: usize, frames: Vec<Frame>) -> Option<Anim> {
        let rgba = super::zeroed(w.checked_mul(h)?.checked_mul(4)?)?;
        let max_keys = (KEYS_BYTES / rgba.len().max(1)).max(1);
        let key_every = frames.len().div_ceil(max_keys).max(4);
        Some(Anim { w, h, frames, canvas: Image { w: w as u32, h: h as u32, rgba }, saved: Vec::new(), cur: usize::MAX, keys: Vec::new(), key_every })
    }
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Composites frames up to `i` (from the start when going back) and returns the canvas (not a copy).
    pub fn goto(&mut self, i: usize) -> &Image {
        let i = i.min(self.frames.len() - 1);
        if self.cur == usize::MAX || i < self.cur {
            // back: from the nearest kept state, or from the start
            match self.keys.iter().rev().find(|k| k.0 <= i) {
                Some((k, c, sv)) => {
                    self.canvas.rgba.copy_from_slice(c);
                    self.saved.clone_from(sv);
                    self.cur = *k;
                }
                None => {
                    self.canvas.rgba.fill(0);
                    self.cur = usize::MAX;
                }
            }
        }
        while self.cur == usize::MAX || self.cur < i {
            let next = if self.cur == usize::MAX { 0 } else { self.cur + 1 };
            if self.cur != usize::MAX {
                self.dispose(self.cur);
            }
            self.draw(next);
            self.cur = next;
            if next > 0 && next % self.key_every == 0 && self.keys.last().is_none_or(|k| k.0 < next) {
                let sv = if self.frames[next].dispose == Dispose::Previous { self.saved.clone() } else { Vec::new() };
                self.keys.push((next, self.canvas.rgba.clone(), sv));
            }
        }
        &self.canvas
    }

    fn dispose(&mut self, i: usize) {
        let f = &self.frames[i];
        match f.dispose {
            Dispose::Clear => {
                for y in f.y..(f.y + f.h).min(self.h) {
                    let a = (y * self.w + f.x.min(self.w)) * 4;
                    let b = (y * self.w + (f.x + f.w).min(self.w)) * 4;
                    self.canvas.rgba[a..b].fill(0);
                }
            }
            Dispose::Previous if !self.saved.is_empty() => self.canvas.rgba.copy_from_slice(&self.saved),
            _ => {}
        }
    }

    fn draw(&mut self, i: usize) {
        if self.frames[i].dispose == Dispose::Previous {
            self.saved.clone_from(&self.canvas.rgba);
        }
        let f = &self.frames[i];
        // frames are decoded while playing, on the UI thread: a damaged frame must not take the program down
        let img = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &f.src {
            Src::Gif { interlaced, palette, transp, min_code, data } => gif::frame_rgba(f.w, f.h, *interlaced, palette, *transp, *min_code, data),
            Src::Png(d) => png::decode(d),
            Src::Webp(d) => webp::decode(d),
        }))
        .ok()
        .flatten();
        let Some(img) = img.filter(|i| i.rgba.len() >= i.w as usize * i.h as usize * 4) else { return };
        let (fw, fh) = (img.w as usize, img.h as usize);
        for y in 0..fh {
            let cy = f.y + y;
            if cy >= self.h {
                break;
            }
            for x in 0..fw {
                let cx = f.x + x;
                if cx >= self.w {
                    break;
                }
                let s = &img.rgba[(y * fw + x) * 4..(y * fw + x) * 4 + 4];
                let o = (cy * self.w + cx) * 4;
                if !f.blend || s[3] == 255 {
                    self.canvas.rgba[o..o + 4].copy_from_slice(s);
                } else if s[3] > 0 {
                    // straight-alpha "over"
                    let (sa, da) = (s[3] as u32, self.canvas.rgba[o + 3] as u32);
                    let oa = sa * 255 + da * (255 - sa); // ×255
                    for k in 0..3 {
                        let v = (s[k] as u32 * sa * 255 + self.canvas.rgba[o + k] as u32 * da * (255 - sa)) / oa.max(1);
                        self.canvas.rgba[o + k] = v.min(255) as u8;
                    }
                    self.canvas.rgba[o + 3] = (oa / 255) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod keys_test {
    /// ANIM_FILES="a b": every frame reached by going back (from kept states) equals the frame composited from the start
    #[test]
    #[ignore]
    fn back_equals_forward() {
        for f in std::env::var("ANIM_FILES").unwrap().split_whitespace() {
            let d = std::fs::read(f).unwrap();
            let ext = std::path::Path::new(f).extension().unwrap().to_string_lossy().to_string();
            let mut a = crate::decode::decode(&d, &ext).ok().unwrap().anim.unwrap();
            let mut fresh = crate::decode::decode(&d, &ext).ok().unwrap().anim.unwrap();
            let n = a.len();
            let reference: Vec<Vec<u8>> = (0..n).map(|i| fresh.goto(i).rgba.clone()).collect();
            a.key_every = 4;
            a.goto(n - 1);
            for i in (0..n).rev().chain([7, 30, 2, 44, 0, 17].into_iter().filter(|&i| i < n)) {
                assert!(a.goto(i).rgba == reference[i], "{} frame {}", f, i);
            }
            println!("{}: {} frames, {} kept states, ok", f, n, a.keys.len());
        }
    }
}
