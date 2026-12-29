// Background decoding. The app says which files it wants (current first, then neighbours); worker threads
// decode them, cut them into GPU-sized tiles and hand them back. Files no longer wanted are dropped.
use crate::decode::{self, anim::Anim, Image};
use eframe::egui::{self, Color32, ColorImage};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::SystemTime;

pub const TILE: u32 = 2048;

pub struct Tile {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub img: ColorImage,
}

pub struct Prepared {
    pub format: &'static str,
    pub detail: String,
    /// Level 0 = the picture, then stored mipmaps (DDS).
    pub levels: Vec<(u32, u32, Vec<Tile>)>,
    pub anim: Option<Anim>,
    pub real_size: Option<(u32, u32)>,
    pub icc: Option<(String, bool)>,
    pub exif: Vec<(String, String)>,
}

pub struct Loaded {
    pub path: PathBuf,
    pub bytes: u64,
    pub modified: Option<SystemTime>,
    pub result: Result<Prepared, String>,
    /// Size in pixels: of the decoded picture, or from the header when a neighbour was skipped as too large.
    pub pixels: u64,
    /// A neighbour larger than its preload limit: not decoded, not an error.
    pub skipped: bool,
}

#[derive(Default)]
struct Shared {
    wanted: Vec<PathBuf>,
    /// Neighbours that are preloaded only up to this many pixels.
    caps: HashMap<PathBuf, u64>,
    inflight: HashSet<PathBuf>,
    done: Vec<Loaded>,
}

pub struct Loader {
    sh: Arc<(Mutex<Shared>, Condvar)>,
}

pub fn tiles(img: &Image) -> Vec<Tile> {
    let mut v = Vec::new();
    let mut y = 0;
    while y < img.h.max(1) {
        let th = TILE.min(img.h - y);
        let mut x = 0;
        while x < img.w.max(1) {
            let tw = TILE.min(img.w - x);
            let mut px = Vec::with_capacity((tw * th) as usize);
            for row in y..y + th {
                let o = (row as usize * img.w as usize + x as usize) * 4;
                for p in img.rgba[o..o + tw as usize * 4].chunks_exact(4) {
                    px.push(Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3]));
                }
            }
            v.push(Tile { x, y, w: tw, h: th, img: ColorImage::new([tw as usize, th as usize], px) });
            x += TILE;
        }
        y += TILE;
    }
    v
}

fn load(path: &Path, cap: Option<u64>) -> Loaded {
    let meta = std::fs::metadata(path).ok();
    let bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let modified = meta.and_then(|m| m.modified().ok());
    // the header says how big it is; a neighbour over its limit is left for when it is shown
    if let Some(cap) = cap {
        if let Some((w, h)) = decode::probe(path) {
            let px = w as u64 * h as u64;
            if px > cap {
                return Loaded { path: path.to_path_buf(), bytes, modified, result: Err(String::new()), pixels: px, skipped: true };
            }
        }
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let result = match std::fs::read(path) {
        Err(e) => Err(format!("Cannot read the file ({})", e.kind())),
        // a worker that panicked would be gone for good: any surprise becomes "cannot decode"
        Ok(d) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            decode::decode(&d, &ext).and_then(|p| {
                let ok = |i: &Image| i.w > 0 && i.h > 0 && i.rgba.len() >= i.w as usize * i.h as usize * 4;
                if !ok(&p.image) || !p.mips.iter().all(ok) {
                    return Err("Cannot decode this file".to_string());
                }
                let mut levels = vec![(p.image.w, p.image.h, tiles(&p.image))];
                for m in &p.mips {
                    levels.push((m.w, m.h, tiles(m)));
                }
                Ok(Prepared { format: p.format, detail: p.detail, levels, anim: p.anim, real_size: p.real_size, icc: p.icc, exif: p.exif })
            })
        }))
        .unwrap_or_else(|_| Err("Cannot decode this file".to_string())),
    };
    let pixels = result.as_ref().map(|p| p.levels.first().map(|l| l.0 as u64 * l.1 as u64).unwrap_or(0)).unwrap_or(0);
    Loaded { path: path.to_path_buf(), bytes, modified, result, pixels, skipped: false }
}

impl Loader {
    pub fn new(threads: usize, repaint: Arc<Mutex<Option<egui::Context>>>) -> Loader {
        let sh: Arc<(Mutex<Shared>, Condvar)> = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        for _ in 0..threads {
            let sh = sh.clone();
            let repaint = repaint.clone();
            std::thread::spawn(move || loop {
                let (path, cap) = {
                    let (m, cv) = &*sh;
                    let mut s = m.lock().unwrap();
                    loop {
                        let next = s.wanted.iter().find(|p| !s.inflight.contains(*p) && !s.done.iter().any(|d| &d.path == *p)).cloned();
                        if let Some(p) = next {
                            s.inflight.insert(p.clone());
                            let cap = s.caps.get(&p).copied();
                            break (p, cap);
                        }
                        s = cv.wait(s).unwrap();
                    }
                };
                let res = load(&path, cap);
                {
                    let (m, _) = &*sh;
                    let mut s = m.lock().unwrap();
                    s.inflight.remove(&path);
                    if s.wanted.contains(&path) {
                        s.done.push(res);
                    }
                }
                if let Some(ctx) = repaint.lock().unwrap().as_ref() {
                    ctx.request_repaint();
                }
            });
        }
        Loader { sh }
    }

    /// Sets the wanted files (most important first), with a pixel limit for neighbours. Finished files that
    /// are no longer wanted are dropped.
    pub fn want(&self, list: Vec<PathBuf>, caps: HashMap<PathBuf, u64>) {
        let (m, cv) = &*self.sh;
        let mut s = m.lock().unwrap();
        s.caps = caps;
        if s.wanted != list {
            s.done.retain(|d| list.contains(&d.path));
            s.wanted = list;
            cv.notify_all();
        }
    }

    /// Takes finished files.
    pub fn take(&self) -> Vec<Loaded> {
        let (m, _) = &*self.sh;
        std::mem::take(&mut m.lock().unwrap().done)
    }

    pub fn busy_with(&self, p: &Path) -> bool {
        let (m, _) = &*self.sh;
        m.lock().unwrap().inflight.contains(p)
    }
}

/// Plays an animation on its own thread: the frame asked for is composited and cut into tiles there, the window
/// only swaps the textures. The thread sleeps while nothing is asked and ends with the player.
pub struct Player {
    pub delays: Vec<u32>,
    req: std::sync::mpsc::Sender<usize>,
    rx: std::sync::mpsc::Receiver<(usize, Vec<Tile>)>,
    /// The last few finished frames (an older answer can arrive after a newer request).
    ready: Vec<(usize, Vec<Tile>)>,
    asked: Option<usize>,
}

impl Player {
    pub fn new(mut anim: Anim, ctx: egui::Context) -> Player {
        let delays = anim.frames.iter().map(|f| f.delay_ms).collect();
        let (req, req_rx) = std::sync::mpsc::channel::<usize>();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(mut i) = req_rx.recv() {
                // only the newest request matters (fast stepping)
                while let Ok(j) = req_rx.try_recv() {
                    i = j;
                }
                let Ok(t) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tiles(anim.goto(i)))) else { break };
                if tx.send((i, t)).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        Player { delays, req, rx, ready: Vec::new(), asked: Some(0) }
    }

    pub fn len(&self) -> usize {
        self.delays.len()
    }

    /// Starts preparing frame `i` (nothing happens when it is already asked for or ready).
    pub fn prepare(&mut self, i: usize) {
        if self.asked != Some(i) {
            self.asked = Some(i);
            let _ = self.req.send(i);
        }
    }

    /// The tiles of frame `i`, once they are ready.
    pub fn take(&mut self, i: usize) -> Option<Vec<Tile>> {
        while let Ok(r) = self.rx.try_recv() {
            if self.ready.len() == 3 {
                self.ready.remove(0);
            }
            self.ready.push(r);
        }
        let k = self.ready.iter().rposition(|r| r.0 == i)?;
        Some(self.ready.remove(k).1)
    }
}

/// What the Info panel shows before the picture is decoded: from the file system and the headers only.
pub struct Quick {
    pub bytes: u64,
    pub modified: Option<SystemTime>,
    pub format: Option<&'static str>,
    pub size: Option<(u32, u32)>,
    pub icc: Option<(String, bool)>,
    pub exif: Vec<(String, String)>,
}

pub fn quick_info(path: &Path) -> Quick {
    let meta = std::fs::metadata(path).ok();
    let bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let modified = meta.and_then(|m| m.modified().ok());
    let size = decode::probe(path);
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let head = crate::platform::with_file_bytes(path, |d| {
        std::panic::catch_unwind(|| {
            let fmt = decode::sniff(d, &ext)?;
            let (exif, icc) = decode::metadata(d, fmt, true);
            let icc = icc.map(|i| {
                let (name, prof) = decode::icc_label(&i);
                (name, prof.is_some() && decode::COLOR_MANAGE.load(std::sync::atomic::Ordering::Relaxed))
            });
            Some((fmt, icc, exif))
        })
        .ok()
        .flatten()
    })
    .flatten();
    let (format, icc, exif) = match head {
        Some((f, i, e)) => (Some(f), i, e),
        None => (None, None, Vec::new()),
    };
    Quick { bytes, modified, format, size, icc, exif }
}

#[cfg(test)]
mod quick_test {
    /// QUICK_FILES="a b": time of the header-only Info against the full decode
    #[test]
    #[ignore]
    fn quick_vs_full() {
        for f in std::env::var("QUICK_FILES").unwrap().split_whitespace() {
            let p = std::path::Path::new(f);
            let t = std::time::Instant::now();
            let q = super::quick_info(p);
            let tq = t.elapsed();
            let t = std::time::Instant::now();
            let full = super::load(p, None);
            let tf = t.elapsed();
            println!("{}: quick {:?} {:?} {:?} icc={:?} exif={} | full {:?} ok={}", p.file_name().unwrap().to_string_lossy(), tq, q.format, q.size, q.icc, q.exif.len(), tf, full.result.is_ok());
        }
    }
}
