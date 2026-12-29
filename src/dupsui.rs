// Duplicates mode. Scan: the folder tree, the folders to search, the pictures found and the settings. Matches:
// the groups of copies, best first. Compare: two copies of a group side by side, flipped or as a difference.
// Searching runs on a worker thread; the window is only repainted when it reports something.
use crate::config::Theme;
use crate::dialog::Choice;
use crate::dups::{gpu::Gpu, rank::Ignored, Pic};
use crate::manage::{DragFiles, Manage};
use crate::thumbs::Thumbs;
use eframe::egui::{self, pos2, vec2, Color32, CornerRadius, FontId, Key, Rect, Sense, Stroke, TextureHandle, TextureOptions};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub enum DAct {
    None,
    /// Open this picture in View, with these pictures to browse.
    View(Vec<PathBuf>, PathBuf),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tab {
    Scan,
    Matches,
    Compare,
}

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Side,
    Flip,
    Diff,
}

/// What the right-click menu was opened on.
#[derive(Clone, PartialEq)]
enum MenuOn {
    Sources,
    Picture(usize),
}

const PHASES: [&str; 4] = ["Listing files", "Reading", "Analysing", "Grouping"];
const TITLE_H: f32 = 30.0;
const HEAD_H: f32 = 26.0;
const GROUP_H: f32 = 30.0;
const COPY_H: f32 = 64.0;
const STRIP_H: f32 = 92.0;

struct Job {
    stop: Arc<AtomicBool>,
    phase: Arc<AtomicUsize>,
    done: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
    rx: Receiver<Outcome>,
}

struct Outcome {
    pics: Vec<Pic>,
    groups: Vec<Vec<usize>>,
    gpu: Option<Arc<Gpu>>,
    gpu_note: Option<String>,
    stopped: bool,
}

/// A picture decoded for Compare: its size and its tiles on the graphics card.
struct Full {
    w: u32,
    h: u32,
    tiles: Vec<(Rect, TextureHandle)>,
}

type Tiles = (u32, u32, Vec<crate::loader::Tile>);

pub struct DupsUi {
    pub tab: Tab,
    sources: Vec<PathBuf>,
    src_sel: HashSet<usize>,
    pub deep: bool,
    pics: Vec<Pic>,
    groups: Vec<Vec<usize>>,
    /// the group of each picture
    group_of: Vec<Option<usize>>,
    gen: u64,
    job: Option<Job>,
    regroup_after: bool,
    pub sens: f32,
    pub aspect: f32,
    pub use_gpu: bool,
    pub threads: usize,
    gpu: Option<Arc<Gpu>>,
    gpu_note: String,
    gpu_tried: bool,
    ignored: Ignored,
    checked: HashSet<PathBuf>,
    // Scan: the pictures found
    search: String,
    sort: (usize, bool),
    pcols: [f32; 5],
    pic_focus: Option<usize>,
    shown: Option<(u64, String, (usize, bool), Vec<usize>)>,
    /// the panel that has the keys: 0 folders, 1 pictures
    keys_on: u8,
    // Matches
    m_focus: Option<(usize, usize)>,
    m_scroll: bool,
    // Compare
    cg: usize,
    ca: usize,
    cb: usize,
    look: Look,
    fit: bool,
    /// points per pixel of the larger copy, and the point of the picture at the middle (0–1)
    zoom: f32,
    center: egui::Vec2,
    flip_b: bool,
    full: Vec<(PathBuf, Result<Full, String>)>,
    loading: HashSet<PathBuf>,
    load_tx: Sender<(PathBuf, Result<Tiles, String>)>,
    load_rx: Receiver<(PathBuf, Result<Tiles, String>)>,
    diff: Option<((PathBuf, PathBuf), Result<Full, String>)>,
    diff_rx: Option<Receiver<((PathBuf, PathBuf), Result<Tiles, String>)>>,
    // thumbnails (Matches, Compare)
    thumbs: Thumbs,
    tex: HashMap<PathBuf, TextureHandle>,
    no_thumb: HashSet<PathBuf>,
    file_rx: Option<Receiver<(Vec<PathBuf>, String)>>,
    ask: Option<(Choice, Vec<PathBuf>)>,
    pub message: Option<String>,
    /// right click: where, and the menu rows (command, label, key)
    pub menu: Option<(egui::Pos2, Vec<Option<(&'static str, &'static str, &'static str)>>)>,
    menu_on: Option<MenuOn>,
    pub src_w: f32,
    pub set_w: f32,
    pub widths_changed: bool,
    pub row_h: f32,
    /// where folders can be dropped (for the label that follows the pointer)
    pub drop_rect: Option<Rect>,
    /// after grouping again, Compare stays with the group of this picture
    follow: Option<PathBuf>,
}

fn cores() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4)
}

fn size_text(b: u64) -> String {
    let b = b as f64;
    if b >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.2} GB", b / 1024.0 / 1024.0 / 1024.0)
    } else if b >= 1024.0 * 1024.0 {
        format!("{:.1} MB", b / 1024.0 / 1024.0)
    } else {
        format!("{:.0} KB", (b / 1024.0).ceil())
    }
}

fn folder_of(p: &Path) -> String {
    p.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
}

fn name_of(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}

/// One line of text cut with … to `w`.
fn line(ui: &egui::Ui, s: impl Into<String>, w: f32, size: f32, col: Color32) -> Arc<egui::Galley> {
    let job = egui::text::LayoutJob {
        wrap: egui::text::TextWrapping { max_width: w.max(8.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') },
        ..egui::text::LayoutJob::simple(s.into(), FontId::proportional(size), col, f32::INFINITY)
    };
    ui.painter().layout_job(job)
}

fn text_at(ui: &egui::Ui, x: f32, cy: f32, s: impl Into<String>, w: f32, size: f32, col: Color32) {
    let g = line(ui, s, w, size, col);
    ui.painter().galley(pos2(x, cy - g.size().y / 2.0), g, col);
}

/// The notes of a copy: what the ranking found.
fn notes(p: &Pic) -> String {
    let mut v: Vec<String> = Vec::new();
    if p.upscaled {
        v.push(format!("enlarged ×{:.1}", p.upscale.max(1.0)));
    }
    if p.overlay >= 0.5 {
        v.push("overlay".into());
    }
    if p.smoothed {
        v.push("smoothed".into());
    }
    if p.sharpened {
        v.push("sharpened".into());
    }
    v.join(", ")
}

fn tiles_to_full(ctx: &egui::Context, key: &str, t: Tiles) -> Full {
    let opts = TextureOptions { magnification: egui::TextureFilter::Nearest, minification: egui::TextureFilter::Linear, wrap_mode: egui::TextureWrapMode::ClampToEdge, mipmap_mode: Some(egui::TextureFilter::Linear) };
    let tiles = t
        .2
        .into_iter()
        .enumerate()
        .map(|(i, tl)| {
            let r = Rect::from_min_size(pos2(tl.x as f32, tl.y as f32), vec2(tl.w as f32, tl.h as f32));
            (r, ctx.load_texture(format!("dup{}#{}", key, i), tl.img, opts))
        })
        .collect();
    Full { w: t.0, h: t.1, tiles }
}

fn decode_file(p: &Path) -> Result<crate::decode::Image, String> {
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let d = std::fs::read(p).map_err(|e| format!("Cannot read the file ({})", e.kind()))?;
    std::panic::catch_unwind(|| crate::decode::decode(&d, &ext).map(|p| p.image)).unwrap_or_else(|_| Err("Cannot decode this file".into()))
}

/// The difference of two copies: B scaled to A's size, |A − B| made four times brighter.
fn difference(a: &crate::decode::Image, b: &crate::decode::Image) -> crate::decode::Image {
    let (w, h) = (a.w, a.h);
    let mut out = crate::decode::Image::new(w, h);
    for y in 0..h {
        let by = ((y as u64 * b.h as u64) / h.max(1) as u64).min(b.h as u64 - 1) as usize;
        for x in 0..w {
            let bx = ((x as u64 * b.w as u64) / w.max(1) as u64).min(b.w as u64 - 1) as usize;
            let i = (y as usize * w as usize + x as usize) * 4;
            let j = (by * b.w as usize + bx) * 4;
            for c in 0..3 {
                let d = (a.rgba[i + c] as i32 - b.rgba[j + c] as i32).unsigned_abs() * 4;
                out.rgba[i + c] = d.min(255) as u8;
            }
            out.rgba[i + 3] = 255;
        }
    }
    out
}

fn checkbox(ui: &egui::Ui, c: egui::Pos2, on: bool, hover: bool, t: &Theme, acc: Color32) {
    let r = Rect::from_center_size(c, vec2(15.0, 15.0));
    let p = ui.painter();
    if on {
        p.rect_filled(r, CornerRadius::same(3), acc);
        let s = Stroke::new(1.8, Color32::WHITE);
        p.line_segment([pos2(r.left() + 3.5, c.y), pos2(c.x - 1.0, r.bottom() - 4.0)], s);
        p.line_segment([pos2(c.x - 1.0, r.bottom() - 4.0), pos2(r.right() - 3.0, r.top() + 4.0)], s);
    } else {
        p.rect_stroke(r, CornerRadius::same(3), Stroke::new(1.0, if hover { t.text } else { t.dim }), egui::StrokeKind::Inside);
    }
}

/// A flat button; `primary` in the accent colour.
fn button(ui: &egui::Ui, r: Rect, label: &str, primary: bool, enabled: bool, t: &Theme, acc: Color32) -> egui::Response {
    let resp = ui.interact(r, egui::Id::unique(("dbtn", label)), if enabled { Sense::click() } else { Sense::hover() });
    let fill = if !enabled {
        t.hover.gamma_multiply(0.6)
    } else if primary {
        if resp.hovered() { acc.gamma_multiply(1.15) } else { acc }
    } else if resp.hovered() {
        t.line
    } else {
        t.hover
    };
    ui.painter().rect_filled(r, CornerRadius::same(4), fill);
    let col = if !enabled { t.dim } else if primary { Color32::WHITE } else { t.text };
    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, label, FontId::proportional(13.5), col);
    resp
}

/// A text button of a tool bar at `x` (moves `x` right); `active` underlined.
fn tool(ui: &egui::Ui, x: &mut f32, bar: Rect, label: &str, active: bool, enabled: bool, t: &Theme, acc: Color32) -> egui::Response {
    let g = ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(13.0), t.text);
    let w = g.size().x + 20.0;
    let r = Rect::from_min_size(pos2(*x, bar.top()), vec2(w, bar.height()));
    *x += w + 2.0;
    let resp = ui.interact(r, egui::Id::unique(("dtool", label)), if enabled { Sense::click() } else { Sense::hover() });
    if resp.hovered() && enabled {
        ui.painter().rect_filled(r.shrink2(vec2(1.0, 3.0)), CornerRadius::same(3), t.hover);
    }
    let col = if !enabled { t.dim.gamma_multiply(0.6) } else if active { acc } else { t.text };
    ui.painter().galley(pos2(r.center().x - g.size().x / 2.0, r.center().y - g.size().y / 2.0), g, col);
    if active {
        ui.painter().rect_filled(Rect::from_min_size(pos2(r.left() + 8.0, r.bottom() - 3.0), vec2(w - 16.0, 2.0)), CornerRadius::ZERO, acc);
    }
    resp
}

impl DupsUi {
    pub fn new(set: [f32; 6], repaint: Arc<Mutex<Option<egui::Context>>>) -> DupsUi {
        let (load_tx, load_rx) = std::sync::mpsc::channel();
        DupsUi {
            tab: Tab::Scan,
            sources: Vec::new(),
            src_sel: HashSet::new(),
            deep: true,
            pics: Vec::new(),
            groups: Vec::new(),
            group_of: Vec::new(),
            gen: 0,
            job: None,
            regroup_after: false,
            sens: set[0],
            aspect: set[1],
            use_gpu: set[2] != 0.0,
            threads: if set[3] >= 1.0 { (set[3] as usize).min(cores()) } else { cores() },
            gpu: None,
            gpu_note: String::new(),
            gpu_tried: false,
            ignored: Ignored::default(),
            checked: HashSet::new(),
            search: String::new(),
            sort: (0, false),
            pcols: [0.3, 0.4, 0.56, 0.66, 0.8],
            pic_focus: None,
            shown: None,
            keys_on: 0,
            m_focus: None,
            m_scroll: false,
            cg: 0,
            ca: 0,
            cb: 1,
            look: Look::Side,
            fit: true,
            zoom: 1.0,
            center: vec2(0.5, 0.5),
            flip_b: false,
            full: Vec::new(),
            loading: HashSet::new(),
            load_tx,
            load_rx,
            diff: None,
            diff_rx: None,
            thumbs: Thumbs::new(2, repaint),
            tex: HashMap::new(),
            no_thumb: HashSet::new(),
            file_rx: None,
            ask: None,
            message: None,
            menu: None,
            menu_on: None,
            src_w: set[4],
            set_w: set[5],
            widths_changed: false,
            row_h: 30.0,
            drop_rect: None,
            follow: None,
        }
    }

    /// The settings to keep in the ini file.
    pub fn settings(&self) -> [f32; 6] {
        [self.sens, self.aspect, self.use_gpu as u8 as f32, self.threads as f32, self.src_w, self.set_w]
    }

    /// Percent done while searching.
    pub fn progress(&self) -> Option<u32> {
        let j = self.job.as_ref()?;
        let (ph, d, n) = (j.phase.load(Ordering::Relaxed), j.done.load(Ordering::Relaxed), j.total.load(Ordering::Relaxed));
        let k = if n == 0 { 0.0 } else { d as f32 / n as f32 };
        // the analysis takes most of the time
        let w = [(0.0, 0.02), (0.02, 0.08), (0.1, 0.85), (0.95, 0.05)][ph.min(3)];
        Some(((w.0 + w.1 * k) * 100.0) as u32)
    }

    pub fn status(&self) -> String {
        if let Some(j) = &self.job {
            let (ph, d, n) = (j.phase.load(Ordering::Relaxed), j.done.load(Ordering::Relaxed), j.total.load(Ordering::Relaxed));
            return if n > 0 { format!("{}  {} / {}", PHASES[ph.min(3)], d, n) } else { format!("{}…", PHASES[ph.min(3)]) };
        }
        if self.pics.is_empty() {
            return String::new();
        }
        let copies: usize = self.groups.iter().map(|g| g.len() - 1).sum();
        let bytes: u64 = self.groups.iter().flat_map(|g| g[1..].iter()).map(|&i| self.pics[i].size).sum();
        let mut s = format!("{} pictures   ·   {} groups   ·   {} copies ({})", self.pics.len(), self.groups.len(), copies, size_text(bytes));
        if !self.checked.is_empty() {
            s += &format!("   ·   {} checked", self.checked.len());
        }
        s
    }

    /// Folders (or pictures) to search: dropped here or double-clicked in the tree.
    pub fn add_sources(&mut self, paths: Vec<PathBuf>) {
        for p in paths {
            let key = p.to_string_lossy().to_lowercase();
            if !self.sources.iter().any(|s| s.to_string_lossy().to_lowercase() == key) {
                self.sources.push(p);
            }
        }
    }

    pub fn remove_sources(&mut self) {
        let mut k = 0;
        self.sources.retain(|_| {
            k += 1;
            !self.src_sel.contains(&(k - 1))
        });
        self.src_sel.clear();
    }

    /// Searches the folders again (`scan`), or only groups the pictures again (other settings, ignored pairs).
    fn start(&mut self, scan: bool, ctx: &egui::Context) {
        if self.job.is_some() {
            self.regroup_after = !scan;
            return;
        }
        if scan && self.sources.is_empty() {
            return;
        }
        let pics = std::mem::take(&mut self.pics);
        self.groups.clear();
        self.group_of.clear();
        self.shown = None;
        // the groups are gone until the job is done: nothing may point into them
        self.m_focus = None;
        self.close_picture_menu();
        let (sources, deep, sens, aspect, threads) = (self.sources.clone(), self.deep, self.sens as f64, self.aspect as f64, self.threads.max(1));
        let use_gpu = self.use_gpu && scan;
        let try_gpu = use_gpu && self.gpu.is_none() && !self.gpu_tried;
        if try_gpu {
            self.gpu_tried = true;
        }
        let gpu = self.gpu.clone();
        let ignored = self.ignored.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let (phase, done, total) = (Arc::new(AtomicUsize::new(if scan { 0 } else { 3 })), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (tx, rx) = std::sync::mpsc::channel();
        self.job = Some(Job { stop: stop.clone(), phase: phase.clone(), done: done.clone(), total: total.clone(), rx });
        let c = ctx.clone();
        std::thread::spawn(move || {
            let tick = || c.request_repaint_after(Duration::from_millis(120));
            let mut pics = pics;
            let mut gpu = gpu;
            let mut gpu_note = None;
            if scan {
                let files = crate::dups::scan::list(&sources, deep, &stop);
                // what was analysed before is used again when the file did not change
                let mut old: HashMap<PathBuf, Pic> = pics.into_iter().filter(|p| p.hash.is_some()).map(|p| (p.path.clone(), p)).collect();
                phase.store(1, Ordering::Relaxed);
                total.store(files.len(), Ordering::Relaxed);
                tick();
                let next = AtomicUsize::new(0);
                let found: Vec<(usize, Pic)> = std::thread::scope(|s| {
                    let hands: Vec<_> = (0..threads.min(8))
                        .map(|_| {
                            s.spawn(|| {
                                let mut out = Vec::new();
                                loop {
                                    let k = next.fetch_add(1, Ordering::Relaxed);
                                    if k >= files.len() || stop.load(Ordering::Relaxed) {
                                        break;
                                    }
                                    if let Some(p) = crate::dups::scan::probe(&files[k]) {
                                        out.push((k, p));
                                    }
                                    let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                                    if d & 63 == 0 {
                                        tick();
                                    }
                                }
                                out
                            })
                        })
                        .collect();
                    hands.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
                });
                let mut found = found;
                found.sort_by_key(|f| f.0);
                pics = found
                    .into_iter()
                    .map(|(_, p)| match old.remove(&p.path) {
                        Some(o) if o.size == p.size && o.modified == p.modified => o,
                        _ => p,
                    })
                    .collect();
                if try_gpu {
                    match Gpu::new() {
                        Ok(g) => gpu = Some(Arc::new(g)),
                        Err(e) => gpu_note = Some(e),
                    }
                }
                let todo: Vec<usize> = (0..pics.len()).filter(|&i| pics[i].hash.is_none()).collect();
                phase.store(2, Ordering::Relaxed);
                done.store(0, Ordering::Relaxed);
                total.store(todo.len(), Ordering::Relaxed);
                tick();
                let g = if use_gpu { gpu.as_deref() } else { None };
                crate::dups::scan::analyze_all(&mut pics, &todo, threads, g, &stop, &|d| {
                    done.store(d, Ordering::Relaxed);
                    tick();
                });
            }
            phase.store(3, Ordering::Relaxed);
            done.store(0, Ordering::Relaxed);
            total.store(pics.iter().filter(|p| p.hash.is_some()).count(), Ordering::Relaxed);
            tick();
            let groups = if stop.load(Ordering::Relaxed) {
                None
            } else {
                crate::dups::rank::find_groups(&mut pics, sens, aspect, &ignored, &stop, &|d| {
                    done.store(d, Ordering::Relaxed);
                    tick();
                })
            };
            let stopped = groups.is_none();
            let _ = tx.send(Outcome { pics, groups: groups.unwrap_or_default(), gpu, gpu_note, stopped });
            c.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(o) = self.job.as_ref().and_then(|j| j.rx.try_recv().ok()) {
            self.job = None;
            self.pics = o.pics;
            self.groups = o.groups;
            if o.gpu.is_some() {
                self.gpu = o.gpu;
            }
            if let Some(n) = o.gpu_note {
                self.gpu_note = n;
            }
            self.after_change();
            if let Some(f) = self.follow.take() {
                if let Some(i) = self.pics.iter().position(|p| p.path == f) {
                    if let Some(g) = self.group_of[i] {
                        self.cg = g;
                        self.ca = self.groups[g].iter().position(|&x| x == i).unwrap_or(0);
                        self.cb = if self.ca == 0 { 1 } else { 0 };
                        self.fix_ab();
                    }
                }
            }
            if o.stopped {
                self.message = Some("Stopped".into());
            }
            if self.regroup_after {
                self.regroup_after = false;
                self.start(false, ctx);
            }
        }
        if let Some((gone, msg)) = self.file_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.file_rx = None;
            self.forget(&gone.into_iter().collect());
            self.message = Some(msg);
        }
        while let Ok((p, r)) = self.load_rx.try_recv() {
            self.loading.remove(&p);
            let f = r.map(|t| tiles_to_full(ctx, &p.to_string_lossy(), t));
            self.full.retain(|(q, _)| q != &p);
            self.full.push((p, f));
            // the last few stay (going back and forth between copies)
            while self.full.len() > 4 {
                let _ = self.full.remove(0);
            }
        }
        if let Some((k, r)) = self.diff_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.diff_rx = None;
            let f = r.map(|t| tiles_to_full(ctx, "diff", t));
            self.diff = Some((k, f));
        }
        for (p, img) in self.thumbs.take() {
            match img {
                Some(img) => {
                    let ci = egui::ColorImage::from_rgba_unmultiplied([img.w as usize, img.h as usize], &img.rgba);
                    self.tex.insert(p.clone(), ctx.load_texture(format!("dupt{}", p.to_string_lossy()), ci, TextureOptions::LINEAR));
                }
                None => {
                    self.no_thumb.insert(p);
                }
            }
        }
    }

    /// The groups or the pictures changed: what depends on them is made again.
    fn after_change(&mut self) {
        self.gen += 1;
        self.shown = None;
        self.group_of = vec![None; self.pics.len()];
        for (g, v) in self.groups.iter().enumerate() {
            for &i in v {
                self.group_of[i] = Some(g);
            }
        }
        let live: HashSet<&PathBuf> = self.pics.iter().map(|p| &p.path).collect();
        self.checked.retain(|p| live.contains(p));
        if self.cg >= self.groups.len() {
            self.cg = self.groups.len().saturating_sub(1);
        }
        self.fix_ab();
        if let Some((g, k)) = self.m_focus {
            if g >= self.groups.len() || k >= self.groups[g].len() {
                self.m_focus = None;
            }
        }
        self.pic_focus = self.pic_focus.filter(|&i| i < self.pics.len());
        self.close_picture_menu();
    }

    /// The right-click menu of a picture holds its index, which is not valid any more when the pictures change.
    fn close_picture_menu(&mut self) {
        if matches!(self.menu_on, Some(MenuOn::Picture(_))) {
            self.menu_on = None;
            self.menu = None;
        }
    }

    fn fix_ab(&mut self) {
        let n = self.groups.get(self.cg).map(|g| g.len()).unwrap_or(0);
        if n < 2 {
            self.ca = 0;
            self.cb = 0;
            return;
        }
        self.ca = self.ca.min(n - 1);
        self.cb = self.cb.min(n - 1);
        if self.ca == self.cb {
            self.cb = if self.ca == 0 { 1 } else { 0 };
        }
    }

    /// Files moved or deleted: out of the pictures and the groups (a group of one is no group).
    fn forget(&mut self, gone: &HashSet<PathBuf>) {
        if gone.is_empty() {
            return;
        }
        let mut map = vec![usize::MAX; self.pics.len()];
        let mut keep = Vec::with_capacity(self.pics.len());
        for (i, p) in std::mem::take(&mut self.pics).into_iter().enumerate() {
            if !gone.contains(&p.path) {
                map[i] = keep.len();
                keep.push(p);
            }
        }
        self.pics = keep;
        self.groups = std::mem::take(&mut self.groups)
            .into_iter()
            .map(|g| g.into_iter().filter_map(|i| (map[i] != usize::MAX).then(|| map[i])).collect::<Vec<_>>())
            .filter(|g| g.len() >= 2)
            .collect();
        self.full.retain(|(p, _)| !gone.contains(p));
        self.after_change();
    }

    fn delete(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        if paths.is_empty() || self.file_rx.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let c = ctx.clone();
        std::thread::spawn(move || {
            let gone = crate::platform::move_to_trash_many(&paths);
            let failed = paths.len() - gone.len();
            let mut msg = format!("{} moved to the Recycle Bin", if gone.len() == 1 { "1 picture".to_string() } else { format!("{} pictures", gone.len()) });
            if failed > 0 {
                msg += &format!(", {} could not be deleted", failed);
            }
            let _ = tx.send((gone, msg));
            c.request_repaint();
        });
        self.file_rx = Some(rx);
    }

    fn move_to(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        if paths.is_empty() || self.file_rx.is_some() {
            return;
        }
        let start = paths[0].parent().map(|d| d.to_path_buf());
        let Some(dest) = crate::platform::folder_dialog(start.as_deref()) else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let c = ctx.clone();
        std::thread::spawn(move || {
            let res = match crate::fileops::plan(&paths, &dest, true, false) {
                Err(e) => (Vec::new(), e),
                Ok(plan) => {
                    let out = crate::fileops::run(plan, crate::fileops::Existing::KeepBoth);
                    let gone = out.done.iter().filter_map(|d| if let crate::fileops::Done::Moved { from, .. } = d { Some(from.clone()) } else { None }).collect();
                    (gone, out.message())
                }
            };
            let _ = tx.send(res);
            c.request_repaint();
        });
        self.file_rx = Some(rx);
    }

    fn checked_list(&self) -> Vec<PathBuf> {
        // in the order of the groups
        self.groups.iter().flatten().map(|&i| &self.pics[i].path).filter(|p| self.checked.contains(*p)).cloned().collect()
    }

    fn ask_delete(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let n = paths.len();
        let lines = vec![format!("Move {} to the Recycle Bin?", if n == 1 { format!("\u{201C}{}\u{201D}", name_of(&paths[0])) } else { format!("{} pictures", n) })];
        self.ask = Some((Choice::new("Delete", lines, vec!["Delete", "Cancel"], 0), paths));
    }

    /// A command of the right-click menu.
    pub fn menu_command(&mut self, cmd: &str, ctx: &egui::Context) -> DAct {
        let on = self.menu_on.take();
        match (cmd, on) {
            ("d_remove", _) => self.remove_sources(),
            ("d_clear", _) => {
                self.sources.clear();
                self.src_sel.clear();
            }
            ("d_open", Some(MenuOn::Picture(i))) => return self.view(i),
            ("d_show", Some(MenuOn::Picture(i))) => crate::platform::show_in_folder(&self.pics[i].path),
            ("d_compare", Some(MenuOn::Picture(i))) => self.compare_with(i),
            ("d_check", Some(MenuOn::Picture(i))) => {
                let p = self.pics[i].path.clone();
                if !self.checked.remove(&p) {
                    self.checked.insert(p);
                }
            }
            ("d_delete", Some(MenuOn::Picture(i))) => self.ask_delete(vec![self.pics[i].path.clone()]),
            _ => {}
        }
        let _ = ctx;
        DAct::None
    }

    fn view(&self, i: usize) -> DAct {
        let p = self.pics[i].path.clone();
        let list = match self.group_of.get(i).copied().flatten() {
            Some(g) => self.groups[g].iter().map(|&k| self.pics[k].path.clone()).collect(),
            None => vec![p.clone()],
        };
        DAct::View(list, p)
    }

    /// Compare: picture `i` as B, the best of its group as A (or the second best when `i` is the best).
    fn compare_with(&mut self, i: usize) {
        let Some(g) = self.group_of.get(i).copied().flatten() else { return };
        let k = self.groups[g].iter().position(|&x| x == i).unwrap_or(0);
        self.cg = g;
        self.ca = if k == 0 { 1 } else { 0 };
        self.cb = k;
        if k == 0 {
            std::mem::swap(&mut self.ca, &mut self.cb);
        }
        self.fix_ab();
        self.flip_b = false;
        self.tab = Tab::Compare;
    }

    fn menu_for_picture(&mut self, i: usize, at: egui::Pos2) {
        let mut items = vec![Some(("d_open", "Open", "")), Some(("d_show", "Open in File Manager", "")), None];
        if self.group_of.get(i).copied().flatten().is_some() {
            items.push(Some(("d_compare", "Compare", "")));
            items.push(Some(("d_check", if self.checked.contains(&self.pics[i].path) { "Uncheck" } else { "Check" }, "Space")));
            items.push(None);
        }
        items.push(Some(("d_delete", "Delete", "")));
        self.menu_on = Some(MenuOn::Picture(i));
        self.menu = Some((at, items));
    }

    /// The tabs Scan / Matches / Compare in the top bar from `x`.
    pub fn tabs_ui(&mut self, ui: &egui::Ui, x: f32, bar: Rect, t: &Theme, acc: Color32) {
        let mut x = x;
        let m = if self.groups.is_empty() { "Matches".to_string() } else { format!("Matches  {}", self.groups.len()) };
        let has = !self.groups.is_empty();
        for (label, tab, en) in [("Scan".to_string(), Tab::Scan, true), (m, Tab::Matches, true), ("Compare".to_string(), Tab::Compare, has)] {
            if tool(ui, &mut x, bar, &label, self.tab == tab, en, t, acc).clicked() {
                self.tab = tab;
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, area: Rect, manage: Option<&mut Manage>, t: &Theme, acc: Color32, keys: bool) -> DAct {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        self.drop_rect = None;
        let mut act = DAct::None;
        let keys = keys && self.ask.is_none() && self.menu.is_none();
        match self.tab {
            Tab::Scan => act = self.scan_ui(ui, area, manage, t, acc, keys),
            Tab::Matches => act = self.matches_ui(ui, area, t, acc, keys),
            Tab::Compare => self.compare_ui(ui, area, t, acc, keys),
        }
        if let Some((c, paths)) = self.ask.as_mut() {
            if let Some(a) = c.ui(&ctx, t, acc) {
                let paths = std::mem::take(paths);
                self.ask = None;
                if a == 0 {
                    self.delete(paths, &ctx);
                }
            }
        }
        // thumbnails stay on the graphics card only for what is near
        if self.tex.len() > 600 {
            let near: HashSet<PathBuf> = self.near_paths();
            self.tex.retain(|k, _| near.contains(k));
        }
        act
    }

    fn near_paths(&self) -> HashSet<PathBuf> {
        let lo = self.m_focus.map(|f| f.0).unwrap_or(self.cg).saturating_sub(60);
        self.groups.iter().skip(lo).take(120).flatten().map(|&i| self.pics[i].path.clone()).collect()
    }

    fn thumb(&mut self, p: &Path, want: &mut Vec<PathBuf>) -> Option<TextureHandle> {
        if let Some(t) = self.tex.get(p) {
            return Some(t.clone());
        }
        if !self.no_thumb.contains(p) {
            want.push(p.to_path_buf());
        }
        None
    }

    // ---------------------------------------------------------------- Scan

    fn scan_ui(&mut self, ui: &mut egui::Ui, area: Rect, manage: Option<&mut Manage>, t: &Theme, acc: Color32, keys: bool) -> DAct {
        let ctx = ui.ctx().clone();
        let mut left = area.left();
        if let Some(m) = manage {
            let (tree, add) = m.tree_panel(ui, area, t, acc);
            left = tree.right();
            if let Some(p) = add {
                self.add_sources(vec![p]);
            }
        }
        let rest = Rect::from_min_max(pos2(left, area.top()), area.max);
        let set_w = self.set_w.clamp(300.0, (rest.width() - 420.0).max(300.0));
        let src_w = self.src_w.clamp(180.0, (rest.width() - set_w - 240.0).max(180.0));
        let sr = Rect::from_min_size(rest.min, vec2(src_w, rest.height()));
        let setr = Rect::from_min_max(pos2(rest.right() - set_w, rest.top()), rest.max);
        let pr = Rect::from_min_max(pos2(sr.right(), rest.top()), pos2(setr.left(), rest.bottom()));
        if let Some(p) = ctx.input(|i| if i.pointer.any_pressed() { i.pointer.interact_pos() } else { None }) {
            if sr.contains(p) {
                self.keys_on = 0;
            } else if pr.contains(p) {
                self.keys_on = 1;
            }
        }
        self.sources_ui(ui, sr, t, acc, keys && self.keys_on == 0);
        let act = self.pictures_ui(ui, pr, t, acc, keys && self.keys_on == 1);
        self.settings_ui(ui, setr, t, acc);
        for (k, x) in [(0, sr.right()), (1, setr.left())] {
            let er = Rect::from_min_max(pos2(x - 3.0, area.top()), pos2(x + 3.0, area.bottom()));
            let r = ui.interact(er, egui::Id::unique(("dup_edge", k)), Sense::drag());
            if r.hovered() || r.dragged() {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if r.dragged() {
                let d = r.drag_delta().x;
                if k == 0 {
                    self.src_w = (src_w + d).clamp(180.0, 900.0);
                } else {
                    self.set_w = (set_w - d).clamp(300.0, 800.0);
                }
            }
            if r.drag_stopped() {
                self.widths_changed = true;
            }
            ui.painter().line_segment([pos2(x, area.top()), pos2(x, area.bottom())], Stroke::new(1.0, t.line));
        }
        act
    }

    /// Title bar (30 px) with a title and a dim note; returns where the note ends.
    fn title(ui: &egui::Ui, r: Rect, t: &Theme, title: &str, sub: &str) -> (Rect, f32) {
        let tb = Rect::from_min_size(r.min, vec2(r.width(), TITLE_H));
        let p = ui.painter();
        p.rect_filled(tb, CornerRadius::ZERO, t.bar);
        let g = p.text(pos2(tb.left() + 12.0, tb.center().y), egui::Align2::LEFT_CENTER, title, FontId::proportional(14.5), t.text);
        let g2 = p.text(pos2(g.right() + 10.0, tb.center().y), egui::Align2::LEFT_CENTER, sub, FontId::proportional(12.0), t.dim);
        (tb, g2.right())
    }

    /// Column header under a title bar: names at the edges `edges` (shares of the width), the edges can be
    /// dragged when `drag`. Returns the column clicked.
    fn header(ui: &egui::Ui, hr: Rect, t: &Theme, names: &[&str], edges: &mut [f32], drag: bool, id: &str, sort: Option<(usize, bool)>, changed: &mut bool) -> Option<usize> {
        let p = ui.painter().clone();
        let ppp = ui.ctx().pixels_per_point();
        p.rect_filled(hr, CornerRadius::ZERO, t.bar);
        let w = hr.width() - 16.0;
        let x_of = |k: usize, e: &[f32]| hr.left() + 12.0 + if k == 0 { 0.0 } else { e[k - 1] * w };
        let mut clicked = None;
        for k in 0..names.len() {
            let x0 = x_of(k, edges);
            let x1 = if k + 1 < names.len() { x_of(k + 1, edges) } else { hr.right() - 4.0 };
            let cr = Rect::from_min_max(pos2(x0 - 6.0, hr.top()), pos2(x1 - 6.0, hr.bottom()));
            let mut col = t.dim;
            if sort.is_some() {
                let resp = ui.interact(cr, egui::Id::unique((id, "hc", k)), Sense::click());
                if resp.hovered() {
                    col = t.text;
                }
                if resp.clicked() {
                    clicked = Some(k);
                }
            }
            let g = line(ui, names[k], x1 - x0 - 22.0, 12.5, col);
            let gr = g.size();
            ui.painter().galley(pos2(x0, hr.center().y - gr.y / 2.0), g, col);
            if let Some((s, d)) = sort.filter(|s| s.0 == k) {
                // a small chevron: up = ascending
                let _ = s;
                let (cx, cy) = (x0 + gr.x + 8.0, hr.center().y);
                let dy = if d { 2.0 } else { -2.0 };
                let st = Stroke::new(1.0, t.dim);
                p.line_segment([pos2(cx - 3.5, cy - dy), pos2(cx, cy + dy)], st);
                p.line_segment([pos2(cx, cy + dy), pos2(cx + 3.5, cy - dy)], st);
            }
        }
        if drag {
            let n = edges.len();
            for k in 0..n {
                let x = ((x_of(k + 1, edges) - 6.0) * ppp).round() / ppp + 0.5 / ppp;
                let er = Rect::from_min_max(pos2(x - 4.0, hr.top()), pos2(x + 4.0, hr.bottom()));
                let resp = ui.interact(er, egui::Id::unique((id, "he", k)), Sense::drag()).on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
                if resp.dragged() {
                    let m = (48.0 / w).min(0.1);
                    let lo = if k == 0 { m } else { edges[k - 1] + m };
                    let hi = if k + 1 == n { 1.0 - m } else { edges[k + 1] - m };
                    edges[k] = (edges[k] + resp.drag_delta().x / w).clamp(lo, hi);
                }
                if resp.drag_stopped() {
                    *changed = true;
                }
                let col = if resp.hovered() || resp.dragged() { t.dim } else { t.line };
                p.line_segment([pos2(x, hr.top() + 6.0), pos2(x, hr.bottom() - 6.0)], Stroke::new(1.0 / ppp, col));
            }
        }
        let ly = (hr.bottom() * ppp).floor() / ppp - 0.5 / ppp;
        p.line_segment([pos2(hr.left(), ly), pos2(hr.right(), ly)], Stroke::new(1.0 / ppp, t.line));
        clicked
    }

    fn sources_ui(&mut self, ui: &mut egui::Ui, r: Rect, t: &Theme, acc: Color32, keys: bool) {
        let ctx = ui.ctx().clone();
        ui.painter().rect_filled(r, CornerRadius::ZERO, t.bg);
        let n = self.sources.len();
        let (tb, end) = Self::title(ui, r, t, "Folders", &if n > 0 { n.to_string() } else { String::new() });
        let cb = Rect::from_min_max(pos2(tb.right() - 108.0, tb.top()), pos2(tb.right() - 8.0, tb.bottom()));
        if cb.left() > end + 8.0 {
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(cb).layout(egui::Layout::left_to_right(egui::Align::Center)));
            c.add_enabled(self.job.is_none(), egui::Checkbox::new(&mut self.deep, egui::RichText::new("Subfolders").size(12.5)));
        }
        let hr = Rect::from_min_size(pos2(r.left(), tb.bottom()), vec2(r.width(), HEAD_H));
        let mut e = [0.5f32];
        Self::header(ui, hr, t, &["Name", "Location"], &mut e, false, "srch", None, &mut false);
        let list = Rect::from_min_max(pos2(r.left(), hr.bottom()), r.max);
        self.drop_rect = Some(list);
        if keys && !ctx.egui_wants_keyboard_input() {
            ctx.input(|i| {
                if i.key_pressed(Key::Delete) {
                    self.remove_sources();
                }
                if i.modifiers.command && i.key_pressed(Key::A) {
                    self.src_sel = (0..self.sources.len()).collect();
                }
            });
        }
        // folders let go here (from the tree or the folder of Manage); the Explorer's come through the app
        let pointer = ctx.pointer_latest_pos();
        let over = pointer.map(|q| list.contains(q)).unwrap_or(false);
        if over && egui::DragAndDrop::has_payload_of_type::<DragFiles>(&ctx) {
            ui.painter().rect_stroke(list, CornerRadius::ZERO, Stroke::new(2.0, acc), egui::StrokeKind::Inside);
            if ctx.input(|i| i.pointer.any_released()) {
                if let Some(d) = egui::DragAndDrop::take_payload::<DragFiles>(&ctx) {
                    self.add_sources(d.0.clone());
                }
            }
        }
        let rh = self.row_h;
        let bg = ui.interact(list, egui::Id::unique("src_bg"), Sense::click());
        if bg.clicked() {
            self.src_sel.clear();
        }
        if bg.secondary_clicked() {
            self.src_sel.clear();
            if let Some(p) = bg.interact_pointer_pos() {
                self.menu_on = Some(MenuOn::Sources);
                self.menu = Some((p, vec![Some(("d_clear", "Clear", ""))]));
            }
        }
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list).layout(egui::Layout::top_down(egui::Align::Min)));
        child.set_clip_rect(list);
        let mut click: Option<(usize, egui::Modifiers, bool)> = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("sources").show_rows(&mut child, rh, n, |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for i in range {
                let (rr, resp) = ui.allocate_exact_size(vec2(list.width(), rh), Sense::click());
                let sel = self.src_sel.contains(&i);
                if sel {
                    ui.painter().rect_filled(rr, CornerRadius::ZERO, acc.gamma_multiply(0.35));
                } else if resp.hovered() {
                    ui.painter().rect_filled(rr, CornerRadius::ZERO, t.hover);
                }
                let p = &self.sources[i];
                let w = list.width() - 16.0;
                text_at(ui, rr.left() + 12.0, rr.center().y, name_of(p), w * 0.5 - 10.0, 13.0, t.text);
                text_at(ui, rr.left() + 12.0 + w * 0.5, rr.center().y, folder_of(p), w * 0.5 - 6.0, 12.5, t.dim);
                if resp.clicked() {
                    click = Some((i, ui.input(|i| i.modifiers), false));
                }
                if resp.secondary_clicked() {
                    click = Some((i, egui::Modifiers::NONE, true));
                }
            }
        });
        if let Some((i, m, menu)) = click {
            if menu {
                if !self.src_sel.contains(&i) {
                    self.src_sel = HashSet::from([i]);
                }
                if let Some(p) = ctx.pointer_latest_pos() {
                    self.menu_on = Some(MenuOn::Sources);
                    self.menu = Some((p, vec![Some(("d_remove", "Remove", "Del")), Some(("d_clear", "Clear", ""))]));
                }
            } else if m.command {
                if !self.src_sel.remove(&i) {
                    self.src_sel.insert(i);
                }
            } else {
                self.src_sel = HashSet::from([i]);
            }
        }
    }

    /// The pictures to list: searched and sorted (made again only when something changed).
    fn shown_list(&mut self) -> Vec<usize> {
        if let Some((g, s, o, v)) = &self.shown {
            if *g == self.gen && *s == self.search && *o == self.sort {
                return v.clone();
            }
        }
        let q = self.search.trim().to_lowercase();
        let mut v: Vec<usize> = (0..self.pics.len())
            .filter(|&i| {
                if q.is_empty() {
                    return true;
                }
                let p = &self.pics[i];
                p.path.to_string_lossy().to_lowercase().contains(&q) || p.format.to_lowercase() == q
            })
            .collect();
        let pics = &self.pics;
        let (col, desc) = self.sort;
        v.sort_by(|&a, &b| {
            let (x, y) = (&pics[a], &pics[b]);
            let o = match col {
                1 => x.format.cmp(y.format),
                2 => x.pixels().cmp(&y.pixels()),
                3 => x.size.cmp(&y.size),
                4 => x.quality.cmp(&y.quality),
                5 => folder_of(&x.path).to_lowercase().cmp(&folder_of(&y.path).to_lowercase()),
                _ => std::cmp::Ordering::Equal,
            };
            o.then_with(|| name_of(&x.path).to_lowercase().cmp(&name_of(&y.path).to_lowercase()))
        });
        if desc {
            v.reverse();
        }
        self.shown = Some((self.gen, self.search.clone(), self.sort, v.clone()));
        v
    }

    fn pictures_ui(&mut self, ui: &mut egui::Ui, r: Rect, t: &Theme, acc: Color32, keys: bool) -> DAct {
        let ctx = ui.ctx().clone();
        ui.painter().rect_filled(r, CornerRadius::ZERO, t.bg);
        let list_v = self.shown_list();
        let sub = if self.pics.is_empty() {
            String::new()
        } else if list_v.len() != self.pics.len() {
            format!("{} of {}", list_v.len(), self.pics.len())
        } else {
            self.pics.len().to_string()
        };
        let (tb, end) = Self::title(ui, r, t, "Pictures", &sub);
        // search
        let sw = 180.0f32.min(tb.width() - (end - tb.left()) - 20.0);
        if sw > 80.0 {
            let fr = Rect::from_min_size(pos2(tb.right() - sw - 8.0, tb.top() + 4.0), vec2(sw, TITLE_H - 8.0));
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(fr).layout(egui::Layout::left_to_right(egui::Align::Center)));
            c.add(egui::TextEdit::singleline(&mut self.search).hint_text("Search").desired_width(sw).font(FontId::proportional(12.5)));
        }
        let hr = Rect::from_min_size(pos2(r.left(), tb.bottom()), vec2(r.width(), HEAD_H));
        let mut changed = false;
        let mut e = self.pcols;
        let names = ["Name", "Format", "Dimensions", "Size", "Quality", "Folder"];
        let sort = self.sort;
        if let Some(k) = Self::header(ui, hr, t, &names, &mut e, true, "pich", Some(sort), &mut changed) {
            self.sort = if sort.0 == k { (k, !sort.1) } else { (k, k == 2 || k == 3) };
        }
        self.pcols = e;
        let list = Rect::from_min_max(pos2(r.left(), hr.bottom()), r.max);
        if let Some(j) = &self.job {
            if self.pics.is_empty() {
                let ph = PHASES[j.phase.load(Ordering::Relaxed).min(3)];
                ui.painter().text(list.center(), egui::Align2::CENTER_CENTER, format!("{}…", ph), FontId::proportional(15.0), t.dim);
            }
        }
        let n = list_v.len();
        let rh = self.row_h;
        let mut act = DAct::None;
        // keys: up / down, Enter opens
        let pos = self.pic_focus.and_then(|f| list_v.iter().position(|&i| i == f));
        if keys && n > 0 && !ctx.egui_wants_keyboard_input() {
            let mut nav = 0i64;
            let mut enter = false;
            ctx.input(|i| {
                for ev in &i.events {
                    if let egui::Event::Key { key, pressed: true, .. } = ev {
                        match key {
                            Key::ArrowDown => nav += 1,
                            Key::ArrowUp => nav -= 1,
                            Key::PageDown => nav += 20,
                            Key::PageUp => nav -= 20,
                            Key::Home => nav = i64::MIN / 2,
                            Key::End => nav = i64::MAX / 2,
                            Key::Enter => enter = true,
                            _ => {}
                        }
                    }
                }
            });
            if nav != 0 {
                let j = (pos.map(|p| p as i64).unwrap_or(-1) + nav).clamp(0, n as i64 - 1) as usize;
                self.pic_focus = Some(list_v[j]);
                self.m_scroll = true;
            }
            if enter {
                if let Some(f) = self.pic_focus {
                    act = self.view(f);
                }
            }
        }
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list).layout(egui::Layout::top_down(egui::Align::Min)));
        child.set_clip_rect(list);
        let mut sa = egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("dpics");
        if self.m_scroll {
            self.m_scroll = false;
            if let Some(p) = self.pic_focus.and_then(|f| list_v.iter().position(|&i| i == f)) {
                let off = ctx.data(|d| d.get_temp::<f32>(egui::Id::unique("dpics_off"))).unwrap_or(0.0);
                let y = p as f32 * rh;
                if y < off {
                    sa = sa.vertical_scroll_offset(y);
                } else if y + rh > off + list.height() {
                    sa = sa.vertical_scroll_offset(y + rh - list.height());
                }
            }
        }
        let e = self.pcols;
        let w = list.width() - 16.0;
        let xs: Vec<f32> = std::iter::once(0.0).chain(e.iter().map(|k| k * w)).map(|x| list.left() + 12.0 + x).collect();
        let mut click: Option<(usize, bool, bool)> = None;
        let out = sa.show_rows(&mut child, rh, n, |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for k in range {
                let i = list_v[k];
                let (rr, resp) = ui.allocate_exact_size(vec2(list.width(), rh), Sense::click());
                if self.pic_focus == Some(i) {
                    ui.painter().rect_filled(rr, CornerRadius::ZERO, acc.gamma_multiply(0.35));
                } else if resp.hovered() {
                    ui.painter().rect_filled(rr, CornerRadius::ZERO, t.hover);
                }
                let p = &self.pics[i];
                let cy = rr.center().y;
                let cw = |c: usize| if c + 1 < xs.len() { xs[c + 1] - xs[c] - 10.0 } else { rr.right() - xs[c] - 6.0 };
                // a dot: the picture has copies
                if self.group_of.get(i).copied().flatten().is_some() {
                    ui.painter().circle_filled(pos2(rr.left() + 6.0, cy), 2.5, acc);
                }
                let dim = if p.hash.is_none() && !p.note.is_empty() { t.dim } else { t.text };
                text_at(ui, xs[0], cy, name_of(&p.path), cw(0), 13.0, dim);
                text_at(ui, xs[1], cy, p.format, cw(1), 12.5, t.dim);
                text_at(ui, xs[2], cy, format!("{} × {}", p.w, p.h), cw(2), 12.5, t.dim);
                text_at(ui, xs[3], cy, size_text(p.size), cw(3), 12.5, t.dim);
                text_at(ui, xs[4], cy, p.note.clone(), cw(4), 12.5, t.dim);
                text_at(ui, xs[5], cy, folder_of(&p.path), cw(5), 12.5, t.dim);
                if resp.clicked() {
                    click = Some((i, false, false));
                }
                if resp.double_clicked() {
                    click = Some((i, true, false));
                }
                if resp.secondary_clicked() {
                    click = Some((i, false, true));
                }
            }
        });
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("dpics_off"), out.state.clamped_offset().y));
        if let Some((i, double, menu)) = click {
            self.pic_focus = Some(i);
            self.keys_on = 1;
            if double {
                act = self.view(i);
            }
            if menu {
                if let Some(p) = ctx.pointer_latest_pos() {
                    self.menu_for_picture(i, p);
                }
            }
        }
        act
    }

    fn heading(ui: &mut egui::Ui, t: &Theme, s: &str) {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(s).size(15.5).color(t.text));
        ui.add_space(2.0);
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui, r: Rect, t: &Theme, acc: Color32) {
        let ctx = ui.ctx().clone();
        ui.painter().rect_filled(r, CornerRadius::ZERO, t.panel);
        let body = Rect::from_min_max(pos2(r.left() + 18.0, r.top() + 10.0), pos2(r.right() - 14.0, r.bottom() - 54.0));
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(egui::Layout::top_down(egui::Align::Min)));
        c.set_clip_rect(body.expand2(vec2(4.0, 0.0)));
        let mut regroup = false;
        egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("dset").show(&mut c, |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            ui.spacing_mut().slider_width = (ui.available_width() - 190.0).clamp(80.0, 260.0);
            Self::heading(ui, t, "Matching");
            egui::Grid::new("dgrid").num_columns(2).spacing(vec2(14.0, 10.0)).show(ui, |ui| {
                ui.label("Sensitivity");
                let s = ui.add(egui::Slider::new(&mut self.sens, 0.0..=20.0).step_by(1.0).fixed_decimals(0));
                if s.drag_stopped() || (s.changed() && !s.dragged()) {
                    regroup = true;
                }
                ui.end_row();
                ui.label("Aspect tolerance");
                let s = ui.add(egui::Slider::new(&mut self.aspect, 0.0..=20.0).step_by(0.5).fixed_decimals(1).suffix(" %"));
                if s.drag_stopped() || (s.changed() && !s.dragged()) {
                    regroup = true;
                }
                ui.end_row();
            });
            if self.ignored.len() > 0 {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format!("{} ignored {}", self.ignored.len(), if self.ignored.len() == 1 { "pair" } else { "pairs" })).color(t.dim));
                    if ui.small_button("Forget").clicked() {
                        self.ignored.clear();
                        regroup = true;
                    }
                });
            }
            ui.add_space(10.0);
            Self::heading(ui, t, "Processing");
            ui.add_enabled_ui(self.job.is_none(), |ui| {
                ui.checkbox(&mut self.use_gpu, "Graphics card (OpenCL)");
                let state = if !self.use_gpu {
                    String::new()
                } else if let Some(g) = &self.gpu {
                    if g.active() {
                        g.name.clone()
                    } else {
                        format!("Not used: {}", g.problem.lock().map(|s| s.clone()).unwrap_or_default())
                    }
                } else if !self.gpu_note.is_empty() {
                    format!("Not available: {}", self.gpu_note)
                } else {
                    String::new()
                };
                if !state.is_empty() {
                    ui.add(egui::Label::new(egui::RichText::new(state).size(12.5).color(t.dim)).wrap());
                }
                ui.add_space(4.0);
                egui::Grid::new("dgrid2").num_columns(2).spacing(vec2(14.0, 10.0)).show(ui, |ui| {
                    ui.label("Parallel pictures");
                    ui.add(egui::Slider::new(&mut self.threads, 1..=cores()));
                    ui.end_row();
                });
            });
        });
        if regroup {
            self.widths_changed = true; // the settings are saved with the widths
            if !self.pics.is_empty() {
                self.start(false, &ctx);
            }
        }
        // bottom: progress, Stop, Scan
        let by = r.bottom() - 42.0;
        let main = Rect::from_min_size(pos2(r.right() - 18.0 - 110.0, by), vec2(110.0, 30.0));
        let second = Rect::from_min_size(pos2(main.left() - 10.0 - 110.0, by), vec2(110.0, 30.0));
        let running = self.job.is_some();
        if button(ui, second, "Stop", false, running, t, acc).clicked() {
            if let Some(j) = &self.job {
                j.stop.store(true, Ordering::Relaxed);
            }
        }
        if button(ui, main, "Scan", true, !running && !self.sources.is_empty(), t, acc).clicked() {
            self.start(true, &ctx);
        }
        if let Some(j) = &self.job {
            let pr = Rect::from_min_max(pos2(r.left() + 18.0, by + 12.0), pos2(second.left() - 16.0, by + 18.0));
            if pr.width() > 40.0 {
                let (d, n) = (j.done.load(Ordering::Relaxed), j.total.load(Ordering::Relaxed));
                ui.painter().rect_filled(pr, CornerRadius::same(3), t.track);
                let k = if n == 0 { 0.0 } else { d as f32 / n as f32 };
                ui.painter().rect_filled(Rect::from_min_size(pr.min, vec2(pr.width() * k.min(1.0), pr.height())), CornerRadius::same(3), acc);
                let ph = PHASES[j.phase.load(Ordering::Relaxed).min(3)];
                let txt = if n > 0 { format!("{}  {} / {}", ph, d, n) } else { format!("{}…", ph) };
                text_at(ui, pr.left(), pr.top() - 11.0, txt, pr.width(), 12.0, t.dim);
            }
        }
    }

    // ---------------------------------------------------------------- Matches

    /// The rows of the groups: (top, group, copy or None for the group's title).
    fn match_rows(&self) -> (Vec<(f32, usize, Option<usize>)>, f32) {
        let mut v = Vec::new();
        let mut y = 0.0;
        for (g, grp) in self.groups.iter().enumerate() {
            v.push((y, g, None));
            y += GROUP_H;
            for k in 0..grp.len() {
                v.push((y, g, Some(k)));
                y += COPY_H;
            }
            y += 8.0;
        }
        (v, y)
    }

    fn matches_ui(&mut self, ui: &mut egui::Ui, area: Rect, t: &Theme, acc: Color32, keys: bool) -> DAct {
        let ctx = ui.ctx().clone();
        let side_w = 300.0f32.min(area.width() * 0.4);
        let lr = Rect::from_min_max(area.min, pos2(area.right() - side_w, area.bottom()));
        let sr = Rect::from_min_max(pos2(lr.right(), area.top()), area.max);
        ui.painter().rect_filled(lr, CornerRadius::ZERO, t.bg);
        ui.painter().line_segment([pos2(sr.left(), sr.top()), pos2(sr.left(), sr.bottom())], Stroke::new(1.0, t.line));
        let mut act = DAct::None;
        if self.groups.is_empty() {
            let msg = if self.job.is_some() {
                "Searching…"
            } else if self.pics.is_empty() {
                ""
            } else {
                "No duplicates found"
            };
            ui.painter().text(lr.center(), egui::Align2::CENTER_CENTER, msg, FontId::proportional(15.0), t.dim);
        }
        // keys: up / down through the copies, Space checks, Enter compares
        if keys && !self.groups.is_empty() && !ctx.egui_wants_keyboard_input() {
            let flat: Vec<(usize, usize)> = self.groups.iter().enumerate().flat_map(|(g, v)| (0..v.len()).map(move |k| (g, k))).collect();
            let cur = self.m_focus.and_then(|f| flat.iter().position(|&x| x == f));
            let (mut nav, mut space, mut enter, mut del) = (0i64, false, false, false);
            ctx.input(|i| {
                for ev in &i.events {
                    if let egui::Event::Key { key, pressed: true, .. } = ev {
                        match key {
                            Key::ArrowDown => nav += 1,
                            Key::ArrowUp => nav -= 1,
                            Key::PageDown => nav += 8,
                            Key::PageUp => nav -= 8,
                            Key::Home => nav = i64::MIN / 2,
                            Key::End => nav = i64::MAX / 2,
                            Key::Space => space = true,
                            Key::Enter => enter = true,
                            Key::Delete => del = true,
                            _ => {}
                        }
                    }
                }
            });
            if nav != 0 {
                let j = (cur.map(|c| c as i64).unwrap_or(-1) + nav).clamp(0, flat.len() as i64 - 1) as usize;
                self.m_focus = Some(flat[j]);
                self.m_scroll = true;
            }
            if let Some((g, k)) = self.m_focus {
                let i = self.groups[g][k];
                if space {
                    let p = self.pics[i].path.clone();
                    if !self.checked.remove(&p) {
                        self.checked.insert(p);
                    }
                }
                if enter {
                    self.compare_with(i);
                }
                if del {
                    self.ask_delete(vec![self.pics[i].path.clone()]);
                }
            }
        }
        // the list
        let (rows, total) = self.match_rows();
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(lr).layout(egui::Layout::top_down(egui::Align::Min)));
        child.set_clip_rect(lr);
        let mut sa = egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("dmatch");
        if self.m_scroll {
            self.m_scroll = false;
            if let Some(f) = self.m_focus {
                if let Some(&(y, _, _)) = rows.iter().find(|r| r.1 == f.0 && r.2 == Some(f.1)) {
                    let off = ctx.data(|d| d.get_temp::<f32>(egui::Id::unique("dmatch_off"))).unwrap_or(0.0);
                    if y < off + GROUP_H {
                        sa = sa.vertical_scroll_offset((y - GROUP_H).max(0.0));
                    } else if y + COPY_H > off + lr.height() {
                        sa = sa.vertical_scroll_offset(y + COPY_H - lr.height());
                    }
                }
            }
        }
        let mut want = Vec::new();
        let mut click: Option<(usize, usize, u8)> = None; // 0 select, 1 double, 2 menu, 3 check
        let mut group_check: Option<usize> = None;
        let out = sa.show_viewport(&mut child, |ui, vp| {
            ui.set_height(total.max(lr.height()));
            let top = ui.max_rect().top();
            let first = rows.partition_point(|r| r.0 + COPY_H < vp.top());
            for &(y, g, k) in rows[first..].iter() {
                if y > vp.bottom() {
                    break;
                }
                let grp = &self.groups[g];
                match k {
                    None => {
                        let rr = Rect::from_min_size(pos2(lr.left(), top + y), vec2(lr.width(), GROUP_H));
                        ui.painter().rect_filled(rr, CornerRadius::ZERO, t.bar);
                        let bytes: u64 = grp[1..].iter().map(|&i| self.pics[i].size).sum();
                        let g1 = ui.painter().text(pos2(rr.left() + 12.0, rr.center().y), egui::Align2::LEFT_CENTER, format!("Group {}", g + 1), FontId::proportional(13.5), t.text);
                        ui.painter().text(pos2(g1.right() + 10.0, rr.center().y), egui::Align2::LEFT_CENTER, format!("{} copies  ·  {} in copies", grp.len(), size_text(bytes)), FontId::proportional(12.0), t.dim);
                        // check all but the best of this group
                        let br = Rect::from_min_size(pos2(rr.right() - 150.0, rr.top() + 4.0), vec2(140.0, GROUP_H - 8.0));
                        let resp = ui.interact(br, egui::Id::unique(("gchk", g)), Sense::click());
                        let col = if resp.hovered() { t.text } else { t.dim };
                        ui.painter().text(pos2(br.right(), br.center().y), egui::Align2::RIGHT_CENTER, "Check copies", FontId::proportional(12.5), col);
                        if resp.clicked() {
                            group_check = Some(g);
                        }
                    }
                    Some(k) => {
                        let i = grp[k];
                        let rr = Rect::from_min_size(pos2(lr.left(), top + y), vec2(lr.width(), COPY_H));
                        let resp = ui.interact(rr, egui::Id::unique(("mrow", g, k)), Sense::click());
                        let focus = self.m_focus == Some((g, k));
                        let p = &self.pics[i];
                        let checked = self.checked.contains(&p.path);
                        if focus {
                            ui.painter().rect_filled(rr, CornerRadius::ZERO, acc.gamma_multiply(0.35));
                        } else if resp.hovered() {
                            ui.painter().rect_filled(rr, CornerRadius::ZERO, t.hover);
                        }
                        // checkbox
                        let cbr = Rect::from_center_size(pos2(rr.left() + 22.0, rr.center().y), vec2(28.0, 28.0));
                        let cresp = ui.interact(cbr, egui::Id::unique(("mchk", g, k)), Sense::click());
                        checkbox(ui, cbr.center(), checked, cresp.hovered(), t, acc);
                        if cresp.clicked() {
                            click = Some((g, k, 3));
                        }
                        // thumbnail
                        let th = Rect::from_min_size(pos2(rr.left() + 42.0, rr.top() + 4.0), vec2(COPY_H - 8.0, COPY_H - 8.0));
                        let path = p.path.clone();
                        let tex = if let Some(t) = self.tex.get(&path) {
                            Some(t.clone())
                        } else {
                            if !self.no_thumb.contains(&path) {
                                want.push(path.clone());
                            }
                            None
                        };
                        let p = &self.pics[i];
                        if let Some(tex) = tex {
                            let s = tex.size_vec2();
                            let k2 = (th.width() / s.x).min(th.height() / s.y);
                            let ir = Rect::from_center_size(th.center(), s * k2);
                            ui.painter().image(tex.id(), ir, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                        } else {
                            ui.painter().rect_filled(th.shrink(6.0), CornerRadius::same(3), t.hover);
                        }
                        // the texts
                        let x0 = th.right() + 12.0;
                        let right = rr.right() - 12.0;
                        let cols_x = right - 520.0;
                        let name_w = (cols_x - x0 - 12.0).max(80.0);
                        let mut nx = x0;
                        if k == 0 {
                            let br = Rect::from_min_size(pos2(x0, rr.top() + 12.0), vec2(38.0, 16.0));
                            ui.painter().rect_filled(br, CornerRadius::same(3), acc);
                            ui.painter().text(br.center(), egui::Align2::CENTER_CENTER, "BEST", FontId::proportional(10.5), Color32::WHITE);
                            nx += 46.0;
                        }
                        text_at(ui, nx, rr.top() + 20.0, name_of(&p.path), name_w - (nx - x0), 13.5, t.text);
                        text_at(ui, x0, rr.top() + 42.0, folder_of(&p.path), name_w, 12.0, t.dim);
                        if cols_x > x0 + 80.0 {
                            let cy = rr.center().y;
                            text_at(ui, cols_x, cy - 9.0, format!("{} × {}", p.w, p.h), 110.0, 12.5, t.text);
                            text_at(ui, cols_x, cy + 9.0, size_text(p.size), 110.0, 12.0, t.dim);
                            text_at(ui, cols_x + 120.0, cy - 9.0, p.format, 150.0, 12.5, t.text);
                            text_at(ui, cols_x + 120.0, cy + 9.0, p.note.clone(), 150.0, 12.0, t.dim);
                            // score: a bar and the number
                            let bx = cols_x + 280.0;
                            let bar = Rect::from_min_size(pos2(bx, cy - 12.0), vec2(70.0, 4.0));
                            ui.painter().rect_filled(bar, CornerRadius::same(2), t.track);
                            ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(70.0 * (p.score as f32 / 100.0).clamp(0.0, 1.0), 4.0)), CornerRadius::same(2), acc);
                            text_at(ui, bx + 78.0, cy - 10.0, format!("{:.0}", p.score), 40.0, 12.5, t.text);
                            text_at(ui, bx, cy + 9.0, notes(p), right - bx, 12.0, t.dim);
                        }
                        if resp.clicked() {
                            click = Some((g, k, 0));
                        }
                        if resp.double_clicked() {
                            click = Some((g, k, 1));
                        }
                        if resp.secondary_clicked() {
                            click = Some((g, k, 2));
                        }
                    }
                }
            }
        });
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("dmatch_off"), out.state.clamped_offset().y));
        if !want.is_empty() {
            self.thumbs.want(want);
        }
        if let Some(g) = group_check {
            for &i in &self.groups[g][1..] {
                self.checked.insert(self.pics[i].path.clone());
            }
        }
        if let Some((g, k, what)) = click {
            let i = self.groups[g][k];
            self.m_focus = Some((g, k));
            match what {
                1 => self.compare_with(i),
                2 => {
                    if let Some(p) = ctx.pointer_latest_pos() {
                        self.menu_for_picture(i, p);
                    }
                }
                3 => {
                    let p = self.pics[i].path.clone();
                    if !self.checked.remove(&p) {
                        self.checked.insert(p);
                    }
                }
                _ => {}
            }
        }
        // the side: the focused copy, what is checked, and what to do with it
        ui.painter().rect_filled(sr, CornerRadius::ZERO, t.panel);
        let mut y = sr.top() + 16.0;
        if let Some((g, k)) = self.m_focus {
            let i = self.groups[g][k];
            let pv = Rect::from_min_size(pos2(sr.left() + 16.0, y), vec2(sr.width() - 32.0, (sr.width() - 32.0) * 0.75));
            let path = self.pics[i].path.clone();
            let mut w2 = Vec::new();
            if let Some(tex) = self.thumb(&path, &mut w2) {
                let s = tex.size_vec2();
                let k2 = (pv.width() / s.x).min(pv.height() / s.y);
                ui.painter().image(tex.id(), Rect::from_center_size(pv.center(), s * k2), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            if !w2.is_empty() {
                self.thumbs.want(w2);
            }
            y = pv.bottom() + 10.0;
            let p = &self.pics[i];
            for (s, size, col) in [(name_of(&p.path), 13.5, t.text), (format!("{} × {}  ·  {}  ·  {}", p.w, p.h, p.format, size_text(p.size)), 12.5, t.dim), (p.note.clone(), 12.5, t.dim), (notes(p), 12.5, t.dim)] {
                if !s.is_empty() {
                    text_at(ui, sr.left() + 16.0, y + 8.0, s, sr.width() - 32.0, size, col);
                    y += 20.0;
                }
            }
            if ui.interact(pv, egui::Id::unique("mprev"), Sense::click()).double_clicked() {
                act = self.view(i);
            }
        }
        // buttons at the bottom
        let bw = sr.width() - 32.0;
        let has = !self.groups.is_empty();
        let n_checked = self.checked.len();
        let busy = self.file_rx.is_some();
        let mut by = sr.bottom() - 16.0 - 30.0;
        let del = Rect::from_min_size(pos2(sr.left() + 16.0, by), vec2(bw, 30.0));
        by -= 40.0;
        let mv = Rect::from_min_size(pos2(sr.left() + 16.0, by), vec2(bw, 30.0));
        by -= 52.0;
        let clear = Rect::from_min_size(pos2(sr.left() + 16.0, by), vec2(bw, 30.0));
        by -= 40.0;
        let worse = Rect::from_min_size(pos2(sr.left() + 16.0, by), vec2(bw, 30.0));
        if by > y + 10.0 {
            if button(ui, worse, "Check all copies", false, has, t, acc).clicked() {
                for g in &self.groups {
                    for &i in &g[1..] {
                        self.checked.insert(self.pics[i].path.clone());
                    }
                }
            }
            if button(ui, clear, "Clear checks", false, n_checked > 0, t, acc).clicked() {
                self.checked.clear();
            }
            let label_m = if n_checked > 0 { format!("Move {} checked…", n_checked) } else { "Move checked…".into() };
            if button(ui, mv, &label_m, false, n_checked > 0 && !busy, t, acc).clicked() {
                let l = self.checked_list();
                self.move_to(l, &ctx);
            }
            let label_d = if n_checked > 0 { format!("Delete {} checked", n_checked) } else { "Delete checked".into() };
            if button(ui, del, &label_d, true, n_checked > 0 && !busy, t, acc).clicked() {
                let l = self.checked_list();
                self.ask_delete(l);
            }
        }
        act
    }

    // ---------------------------------------------------------------- Compare

    fn want_full(&mut self, p: &Path, ctx: &egui::Context) {
        if self.full.iter().any(|(q, _)| q == p) || self.loading.contains(p) {
            return;
        }
        self.loading.insert(p.to_path_buf());
        let tx = self.load_tx.clone();
        let p = p.to_path_buf();
        let c = ctx.clone();
        std::thread::spawn(move || {
            let r = decode_file(&p).map(|img| (img.w, img.h, crate::loader::tiles(&img)));
            let _ = tx.send((p, r));
            c.request_repaint();
        });
    }

    fn compare_ui(&mut self, ui: &mut egui::Ui, area: Rect, t: &Theme, acc: Color32, keys: bool) {
        let ctx = ui.ctx().clone();
        ui.painter().rect_filled(area, CornerRadius::ZERO, t.bg);
        if self.groups.is_empty() || self.groups[self.cg].len() < 2 {
            self.tab = Tab::Matches;
            return;
        }
        self.fix_ab();
        let grp = self.groups[self.cg].clone();
        let (ia, ib) = (grp[self.ca], grp[self.cb]);
        let (pa, pb) = (self.pics[ia].path.clone(), self.pics[ib].path.clone());
        self.want_full(&pa, &ctx);
        self.want_full(&pb, &ctx);
        // tool bar
        let bar = Rect::from_min_size(area.min, vec2(area.width(), TITLE_H));
        ui.painter().rect_filled(bar, CornerRadius::ZERO, t.bar);
        let mut x = bar.left() + 6.0;
        for (label, l) in [("Side by side", Look::Side), ("Flip", Look::Flip), ("Difference", Look::Diff)] {
            if tool(ui, &mut x, bar, label, self.look == l, true, t, acc).clicked() {
                self.look = l;
            }
        }
        x += 14.0;
        if tool(ui, &mut x, bar, "Fit", self.fit, true, t, acc).clicked() {
            self.fit = true;
        }
        let ppp = ctx.pixels_per_point();
        let one = self.zoom * ppp;
        if tool(ui, &mut x, bar, "100 %", !self.fit && (one - 1.0).abs() < 0.01, true, t, acc).on_hover_text("Of the larger copy").clicked() {
            self.fit = false;
            self.zoom = 1.0 / ppp;
        }
        // right: the group, and what to do with B
        let mut rx = bar.right() - 6.0;
        let right_tool = |ui: &egui::Ui, rx: &mut f32, label: &str, enabled: bool| -> egui::Response {
            let g = ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(13.0), t.text);
            *rx -= g.size().x + 20.0;
            let mut xx = *rx;
            *rx -= 2.0;
            tool(ui, &mut xx, bar, label, false, enabled, t, acc)
        };
        let ng = self.groups.len();
        let mut go: i64 = 0;
        if right_tool(ui, &mut rx, "›", self.cg + 1 < ng).on_hover_text("Next group (Page Down)").clicked() {
            go = 1;
        }
        let gl = format!("Group {} / {}", self.cg + 1, ng);
        let g = ui.painter().layout_no_wrap(gl, FontId::proportional(13.0), t.text);
        rx -= g.size().x + 8.0;
        ui.painter().galley(pos2(rx + 4.0, bar.center().y - g.size().y / 2.0), g, t.text);
        if right_tool(ui, &mut rx, "‹", self.cg > 0).on_hover_text("Previous group (Page Up)").clicked() {
            go = -1;
        }
        rx -= 14.0;
        let mut ignore = false;
        let mut del_b = false;
        let mut mark_b = false;
        if right_tool(ui, &mut rx, "Delete B", self.file_rx.is_none()).on_hover_text("Delete").clicked() {
            del_b = true;
        }
        if right_tool(ui, &mut rx, "Not a copy", true).on_hover_text("B is not shown with this group again (until the program closes)").clicked() {
            ignore = true;
        }
        let marked = self.checked.contains(&pb);
        if right_tool(ui, &mut rx, if marked { "Uncheck B" } else { "Check B" }, true).on_hover_text("Space").clicked() {
            mark_b = true;
        }
        // keys
        let view = Rect::from_min_max(pos2(area.left(), bar.bottom()), pos2(area.right(), area.bottom() - STRIP_H));
        let n = grp.len();
        let mut step_b = 0i64;
        if keys && !ctx.egui_wants_keyboard_input() {
            ctx.input(|i| {
                for ev in &i.events {
                    if let egui::Event::Key { key, pressed: true, .. } = ev {
                        match key {
                            Key::PageDown => go = 1,
                            Key::PageUp => go = -1,
                            Key::ArrowRight => step_b = 1,
                            Key::ArrowLeft => step_b = -1,
                            Key::Space => mark_b = true,
                            Key::Delete => del_b = true,
                            Key::F if self.look == Look::Flip => self.flip_b = !self.flip_b,
                            Key::F => self.look = Look::Flip,
                            Key::S => self.look = Look::Side,
                            Key::D => self.look = Look::Diff,
                            _ => {}
                        }
                    }
                }
            });
        }
        // the pictures
        self.draw_compare(ui, view, ia, ib, t, acc);
        // the strip of the group's copies: left click A, right click B
        let strip = Rect::from_min_max(pos2(area.left(), view.bottom()), area.max);
        ui.painter().rect_filled(strip, CornerRadius::ZERO, t.bar);
        let tw = STRIP_H - 22.0;
        let mut want = Vec::new();
        let mut set_a = None;
        let mut set_b = None;
        let total_w = n as f32 * (tw + 10.0);
        let mut sx = strip.center().x - total_w / 2.0;
        sx = sx.max(strip.left() + 10.0);
        for (k, &i) in grp.iter().enumerate() {
            let cell = Rect::from_min_size(pos2(sx, strip.top() + 6.0), vec2(tw, tw));
            sx += tw + 10.0;
            if cell.left() > strip.right() {
                break;
            }
            let resp = ui.interact(cell, egui::Id::unique(("cstrip", k)), Sense::click());
            let path = self.pics[i].path.clone();
            if let Some(tex) = self.thumb(&path, &mut want) {
                let s = tex.size_vec2();
                let k2 = (cell.width() / s.x).min(cell.height() / s.y);
                ui.painter().image(tex.id(), Rect::from_center_size(cell.center(), s * k2), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            } else {
                ui.painter().rect_filled(cell.shrink(8.0), CornerRadius::same(3), t.hover);
            }
            if resp.hovered() {
                ui.painter().rect_stroke(cell, CornerRadius::same(2), Stroke::new(1.0, t.dim), egui::StrokeKind::Outside);
            }
            let tag = if k == self.ca { Some("A") } else if k == self.cb { Some("B") } else { None };
            if let Some(tag) = tag {
                ui.painter().rect_stroke(cell, CornerRadius::same(2), Stroke::new(2.0, acc), egui::StrokeKind::Outside);
                let tr = Rect::from_min_size(cell.left_top(), vec2(18.0, 16.0));
                ui.painter().rect_filled(tr, CornerRadius::same(2), acc);
                ui.painter().text(tr.center(), egui::Align2::CENTER_CENTER, tag, FontId::proportional(11.0), Color32::WHITE);
            }
            if self.checked.contains(&path) {
                checkbox(ui, pos2(cell.right() - 9.0, cell.top() + 9.0), true, false, t, acc);
            }
            let label = if k == 0 { "BEST".to_string() } else { format!("{:.0}", self.pics[i].score) };
            ui.painter().text(pos2(cell.center().x, cell.bottom() + 9.0), egui::Align2::CENTER_CENTER, label, FontId::proportional(11.5), if k == 0 { acc } else { t.dim });
            if resp.clicked() {
                set_a = Some(k);
            }
            if resp.secondary_clicked() {
                set_b = Some(k);
            }
        }
        if !want.is_empty() {
            self.thumbs.want(want);
        }
        if let Some(k) = set_a {
            if k == self.cb {
                self.cb = self.ca;
            }
            self.ca = k;
        }
        if let Some(k) = set_b {
            if k == self.ca {
                self.ca = self.cb;
            }
            self.cb = k;
        }
        if step_b != 0 {
            // the next copy that is not A
            let mut b = self.cb as i64;
            loop {
                b = (b + step_b).rem_euclid(n as i64);
                if b as usize != self.ca {
                    break;
                }
            }
            self.cb = b as usize;
        }
        if mark_b {
            if !self.checked.remove(&pb) {
                self.checked.insert(pb.clone());
            }
        }
        if ignore {
            // B is not a copy of any picture of this group
            for &k in grp.iter().filter(|&&k| k != ib) {
                let (a, b) = (self.pics[k].clone(), self.pics[ib].clone());
                self.ignored.add(&a, &b);
            }
            self.message = Some(format!("{} is not shown with this group again", name_of(&pb)));
            self.follow = Some(pa.clone());
            self.start(false, &ctx);
            return;
        }
        if del_b {
            self.ask_delete(vec![pb]);
        }
        if go != 0 {
            let g = (self.cg as i64 + go).clamp(0, ng as i64 - 1) as usize;
            if g != self.cg {
                self.cg = g;
                self.ca = 0;
                self.cb = 1;
                self.flip_b = false;
                self.fit = true;
            }
        }
    }

    /// The tiles of a picture at its place: the whole copy is `disp` points wide, the point `center` (0–1) of it
    /// at the middle of `r`.
    fn draw_full(ui: &egui::Ui, r: Rect, f: &Full, disp_w: f32, center: egui::Vec2) {
        let k = disp_w / f.w as f32;
        let dh = f.h as f32 * k;
        let ppp = ui.ctx().pixels_per_point();
        let ox = ((r.center().x - center.x * disp_w) * ppp).round() / ppp;
        let oy = ((r.center().y - center.y * dh) * ppp).round() / ppp;
        let painter = ui.painter().with_clip_rect(r);
        for (tr, tex) in &f.tiles {
            let sr = Rect::from_min_max(pos2(ox + tr.left() * k, oy + tr.top() * k), pos2(ox + tr.right() * k, oy + tr.bottom() * k));
            if sr.intersects(r) {
                painter.image(tex.id(), sr, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
        }
    }

    fn draw_compare(&mut self, ui: &mut egui::Ui, view: Rect, ia: usize, ib: usize, t: &Theme, acc: Color32) {
        let ctx = ui.ctx().clone();
        let (a, b) = (&self.pics[ia], &self.pics[ib]);
        let maxw = a.w.max(b.w).max(1) as f32;
        let aspect = a.h as f32 / a.w.max(1) as f32;
        let info_h = 44.0;
        // the boxes the pictures are drawn in
        let boxes: Vec<Rect> = match self.look {
            Look::Side => {
                let mid = view.center().x;
                vec![Rect::from_min_max(view.min, pos2(mid - 1.0, view.bottom() - info_h)), Rect::from_min_max(pos2(mid + 1.0, view.top()), pos2(view.right(), view.bottom() - info_h))]
            }
            _ => vec![Rect::from_min_max(view.min, pos2(view.right(), view.bottom() - info_h))],
        };
        let bx = boxes[0];
        let fit_zoom = ((bx.width() - 16.0) / maxw).min((bx.height() - 16.0) / (maxw * aspect)).max(0.0001);
        if self.fit {
            self.zoom = fit_zoom;
            self.center = vec2(0.5, 0.5);
        }
        // wheel zooms at the pointer, a drag moves (the same for both)
        let resp = ui.interact(view, egui::Id::unique("cmp_view"), Sense::click_and_drag());
        if let Some(hp) = resp.hover_pos() {
            let wheel = ctx.input(|i| i.smooth_scroll_delta.y);
            if wheel != 0.0 {
                let bi = boxes.iter().position(|r| r.contains(hp)).unwrap_or(0);
                let br = boxes[bi];
                let old = self.zoom;
                let nz = (old * (wheel / 300.0).exp()).clamp(fit_zoom.min(0.02), 32.0 / ctx.pixels_per_point());
                // keep the point under the pointer where it is
                let dw = maxw * old;
                let rel = vec2((hp.x - br.center().x) / dw, (hp.y - br.center().y) / (dw * aspect));
                let ndw = maxw * nz;
                self.center = self.center + rel - vec2((hp.x - br.center().x) / ndw, (hp.y - br.center().y) / (ndw * aspect));
                self.zoom = nz;
                self.fit = false;
            }
        }
        if resp.dragged() {
            let d = resp.drag_delta();
            let dw = maxw * self.zoom;
            self.center -= vec2(d.x / dw, d.y / (dw * aspect));
            self.fit = false;
        }
        if resp.double_clicked() {
            if self.fit {
                self.fit = false;
                self.zoom = 1.0 / ctx.pixels_per_point();
            } else {
                self.fit = true;
            }
        }
        if self.look == Look::Flip && resp.clicked() {
            self.flip_b = !self.flip_b;
        }
        self.center = vec2(self.center.x.clamp(0.0, 1.0), self.center.y.clamp(0.0, 1.0));
        let disp = maxw * self.zoom;
        let (pa, pb) = (a.path.clone(), b.path.clone());
        let full = |p: &PathBuf| self.full.iter().find(|(q, _)| q == p).map(|(_, f)| f);
        let draw_one = |ui: &egui::Ui, r: Rect, p: &PathBuf| match full(p) {
            Some(Ok(f)) => Self::draw_full(ui, r, f, disp, self.center),
            Some(Err(e)) => {
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, e, FontId::proportional(14.0), t.dim);
            }
            None => {
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "Loading…", FontId::proportional(14.0), t.dim);
            }
        };
        match self.look {
            Look::Side => {
                draw_one(ui, boxes[0], &pa);
                draw_one(ui, boxes[1], &pb);
                ui.painter().line_segment([pos2(view.center().x, view.top()), pos2(view.center().x, view.bottom())], Stroke::new(1.0, t.line));
            }
            Look::Flip => {
                if self.flip_b {
                    draw_one(ui, boxes[0], &pb);
                } else {
                    draw_one(ui, boxes[0], &pa);
                }
            }
            Look::Diff => {
                let key = (pa.clone(), pb.clone());
                if self.diff.as_ref().map(|d| d.0 != key).unwrap_or(true) && self.diff_rx.is_none() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let c = ctx.clone();
                    let k2 = key.clone();
                    std::thread::spawn(move || {
                        let r = decode_file(&k2.0).and_then(|x| decode_file(&k2.1).map(|y| difference(&x, &y))).map(|d| (d.w, d.h, crate::loader::tiles(&d)));
                        let _ = tx.send((k2, r));
                        c.request_repaint();
                    });
                    self.diff_rx = Some(rx);
                    self.diff = None;
                }
                match self.diff.as_ref().filter(|d| d.0 == key).map(|d| &d.1) {
                    Some(Ok(f)) => Self::draw_full(ui, boxes[0], f, disp, self.center),
                    Some(Err(e)) => {
                        ui.painter().text(boxes[0].center(), egui::Align2::CENTER_CENTER, e, FontId::proportional(14.0), t.dim);
                    }
                    None => {
                        ui.painter().text(boxes[0].center(), egui::Align2::CENTER_CENTER, "Working…", FontId::proportional(14.0), t.dim);
                    }
                }
            }
        }
        // the lines about A and B
        let info = |p: &Pic, tag: &str, best: bool| -> String {
            let mut s = format!("{}   {}   ·   {} × {}   ·   {}   ·   {}", tag, name_of(&p.path), p.w, p.h, size_text(p.size), p.note);
            s += &format!("   ·   score {:.0}", p.score);
            if best {
                s += "  BEST";
            }
            let n = notes(p);
            if !n.is_empty() {
                s += &format!("   ·   {}", n);
            }
            s
        };
        let best = self.groups[self.cg][0];
        let (la, lb) = (info(a, "A", ia == best), info(b, "B", ib == best));
        let iy = view.bottom() - info_h;
        let ir = Rect::from_min_max(pos2(view.left(), iy), view.max);
        ui.painter().rect_filled(ir, CornerRadius::ZERO, t.bg);
        let col = |on: bool| if on { t.text } else { t.dim };
        match self.look {
            Look::Side => {
                let half = view.width() / 2.0;
                text_at(ui, view.left() + 12.0, iy + 16.0, la, half - 24.0, 12.5, t.text);
                text_at(ui, view.center().x + 12.0, iy + 16.0, lb, half - 24.0, 12.5, t.text);
                let ca = if self.checked.contains(&a.path) { "checked" } else { "" };
                let cb = if self.checked.contains(&b.path) { "checked" } else { "" };
                text_at(ui, view.left() + 12.0, iy + 34.0, ca, half - 24.0, 12.0, acc);
                text_at(ui, view.center().x + 12.0, iy + 34.0, cb, half - 24.0, 12.0, acc);
            }
            _ => {
                text_at(ui, view.left() + 12.0, iy + 12.0, la, view.width() - 24.0, 12.5, col(self.look == Look::Diff || !self.flip_b));
                text_at(ui, view.left() + 12.0, iy + 31.0, lb, view.width() - 24.0, 12.5, col(self.look == Look::Diff || self.flip_b));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_does_not_outlive_the_groups() {
        let ctx = egui::Context::default();
        let mut d = DupsUi::new([90.0, 5.0, 0.0, 2.0, 300.0, 300.0], Arc::new(Mutex::new(None)));
        d.pics = (0..4).map(|n| Pic { path: format!("/x/{}.jpg", n).into(), w: 10, h: 10, ..Default::default() }).collect();
        d.groups = vec![vec![0, 1], vec![2, 3]];
        d.after_change();
        d.tab = Tab::Matches;
        d.m_focus = Some((1, 1));
        d.menu_for_picture(3, pos2(0.0, 0.0));
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(1600.0, 800.0));
        let frame = |d: &mut DupsUi| {
            let inp = egui::RawInput { screen_rect: Some(area), ..Default::default() };
            let _ = ctx.run_ui(inp, |ui| {
                d.ui(ui, area, None, &crate::config::THEMES[0], Color32::GREEN, true);
            });
        };
        frame(&mut d);
        // other settings: the groups are made again, and Matches is drawn while that runs
        d.start(false, &egui::Context::default());
        let (_tx, rx) = std::sync::mpsc::channel();
        d.job.as_mut().unwrap().rx = rx;
        frame(&mut d);
        assert!(d.m_focus.is_none() && d.menu.is_none() && d.menu_on.is_none());
    }
}
