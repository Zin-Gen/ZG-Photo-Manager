// Duplicate search (from Picture Sorter / Pixel Sorter AI): pictures that show the same thing in other sizes,
// formats or compression are found by a perceptual hash, grouped, and their copies ordered best first.
pub mod analyze;
pub mod gpu;
pub mod look;
pub mod model;
pub mod rank;
pub mod scan;

use std::path::PathBuf;

/// A picture of the duplicate search and what was measured on it.
#[derive(Clone, Debug, Default)]
pub struct Pic {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
    pub format: &'static str,
    /// upright size (EXIF orientation applied)
    pub w: u32,
    pub h: u32,
    /// the analysis (None = not analysed yet)
    pub hash: Option<[u64; analyze::HASH_WORDS]>,
    pub mean: i32,
    pub fine: f64,
    pub slope: f64,
    pub quality: u32,
    pub note: String,
    pub coef_flat: f64,
    pub look: Option<[f64; look::LOOK_N]>,
    pub map: Option<Vec<u8>>,
    // set when the copies of a group are ranked
    pub eff_pixels: f64,
    pub upscale: f64,
    pub upscaled: bool,
    pub up_t: f64,
    pub up_base: String,
    pub smoothed: bool,
    pub sharpened: bool,
    pub overlay: f64,
    pub score: f64,
    pub rule_score: f64,
}

impl Pic {
    pub fn pixels(&self) -> u64 {
        self.w as u64 * self.h as u64
    }
    /// The longer side over the shorter one (>= 1).
    pub fn aspect(&self) -> f64 {
        let (a, b) = (self.w.max(self.h), self.w.min(self.h));
        if b == 0 { 0.0 } else { a as f64 / b as f64 }
    }
    pub fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
    /// Takes the results of an analysis.
    pub fn set(&mut self, a: analyze::Analysis) {
        self.hash = Some(a.hash);
        self.mean = a.mean;
        self.fine = a.fine;
        self.slope = a.slope;
        self.quality = a.quality;
        self.note = a.note;
        self.coef_flat = a.coef_flat;
        self.look = a.look;
        self.map = a.map;
    }
}
