// View mode: picture, top bar, status bar, Options.
use crate::config::{Settings, Theme, Wheel, ACCENTS, THEMES};
use crate::decode::is_supported_ext;
use crate::icons::{self, Icon};
use crate::loader::{self, Loader};
use crate::platform::{self, Monitor};
use eframe::egui::{self, pos2, vec2, Color32, CornerRadius, FontId, Key, Mesh, Pos2, Rect, Sense, Stroke, TextureHandle, TextureOptions, Vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::SystemTime;

/// Working name; change it here (and in Cargo.toml, config.rs, platform.rs) when the final one is chosen.
pub const APP_NAME: &str = "ZG Photo Manager";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Neighbours kept ready together at most (pixels); the next picture is always prepared.
const PRELOAD_PIXELS: u64 = 150_000_000;
const TOP_H: f32 = 32.0;
const STATUS_H: f32 = 22.0;
const ZOOMS: [f32; 23] = [0.02, 0.03, 0.05, 0.0625, 0.0833, 0.1, 0.125, 0.1667, 0.25, 0.3333, 0.5, 0.6667, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0, 32.0];

/// Animation frames get no mipmaps: they would be made again for every frame.
fn tex_opts(anim: bool) -> TextureOptions {
    let mipmap_mode = if anim { None } else { Some(egui::TextureFilter::Linear) };
    TextureOptions { magnification: egui::TextureFilter::Nearest, minification: egui::TextureFilter::Linear, wrap_mode: egui::TextureWrapMode::ClampToEdge, mipmap_mode }
}

struct Level {
    w: u32,
    h: u32,
    tiles: Vec<(Tile0, TextureHandle)>,
}
#[derive(Clone, Copy)]
struct Tile0 {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

struct AnimState {
    player: loader::Player,
    frame: usize,
    playing: bool,
    next_at: f64,
    /// frame to show as soon as the player has it ready
    target: Option<usize>,
}

struct Shown {
    bytes: u64,
    modified: Option<SystemTime>,
    format: &'static str,
    detail: String,
    levels: Vec<Level>,
    anim: Option<AnimState>,
    real_size: Option<(u32, u32)>,
    icc: Option<(String, bool)>,
    exif: Vec<(String, String)>,
}

enum Entry {
    Ready(Shown),
    Failed(String),
}

#[derive(Clone, Copy)]
struct View {
    /// fitted to the window (zoom follows the window size)
    fit: bool,
    /// with `fit`: also enlarge small pictures (Fit to window); without: 1:1, only too large pictures shrink
    stretch: bool,
    zoom: f32,
    off: Vec2, // physical pixels, picture centre relative to the view centre
    rot: u32,  // quarter turns clockwise
    mips: bool,
}
impl Default for View {
    fn default() -> Self {
        View { fit: true, stretch: false, zoom: 1.0, off: Vec2::ZERO, rot: 0, mips: false }
    }
}

pub struct ImgApp {
    st: Settings,
    loader: Loader,
    icons: HashMap<Icon, TextureHandle>,
    icon_k: usize,
    folder: Vec<PathBuf>,
    folder_of: Option<PathBuf>,
    /// Sizes in pixels of pictures seen by the loader (for the preload limit).
    px_known: HashMap<PathBuf, u64>,
    folder_rx: Option<Receiver<(PathBuf, Vec<PathBuf>)>>,
    current: Option<PathBuf>,
    shown_path: Option<PathBuf>, // what is on screen (the previous picture stays until the next one is ready)
    entries: HashMap<PathBuf, Entry>,
    view: View,
    fullscreen: bool,
    options: bool,
    opt_page: usize,
    wheel_acc: f32,
    open_rx: Receiver<(PathBuf, Option<Monitor>)>,
    title: String,
    styled: Option<(usize, usize)>,
    dark_title: Option<bool>,
    /// settings changed by dragging (sizes, columns) are written a moment after the last change
    save_at: Option<std::time::Instant>,
    /// frames to step, from the top bar buttons
    step_click: i64,
    /// Info of the current file from its headers, while the picture is still being decoded
    quick: Option<(PathBuf, loader::Quick)>,
    quick_rx: Option<(PathBuf, std::sync::mpsc::Receiver<loader::Quick>)>,
    frames: u64,
    message: Option<(String, f64)>,
    last_dir: Option<PathBuf>,
    manage_mode: bool,
    /// Batch: Manage's tree and folder on the left, the queue and its settings on the right
    batch_mode: bool,
    batch: Option<crate::batch::Batch>,
    /// Duplicates: the search for copies (the tree of Manage on the left)
    dups_mode: bool,
    dups: Option<crate::dupsui::DupsUi>,
    /// files dropped on a folder: the question about existing files, the work running, its undo
    file_ask: Option<(crate::dialog::Choice, crate::fileops::Plan)>,
    file_rx: Option<std::sync::mpsc::Receiver<crate::fileops::Outcome>>,
    undo_files: Option<Vec<crate::fileops::Done>>,
    /// what Ctrl+Z undoes: 1 the last move / copy, 2 the last batch rename
    last_undo: u8,
    /// Right-click menu: position and what it belongs to.
    menu: Option<(Pos2, MenuKind)>,
    menu_cmd: Option<&'static str>,
    pending_manage_act: Option<crate::manage::Act>,
    cache_used: Option<std::sync::mpsc::Receiver<u64>>,
    cache_used_val: Option<u64>,
    /// Cache limit when Options was opened; a lower limit is applied only when Options closes.
    cache_mb_open: Option<u64>,
    cache_win: Option<crate::cachewin::CacheWin>,
    /// Files waiting for "Delete permanently" to be confirmed, whether they come from Manage, and which button
    /// has the keyboard focus (false = Cancel).
    /// The last element: asked because the drive has no Recycle Bin (plain Delete would delete for good).
    confirm: Option<(Vec<PathBuf>, bool, bool, bool)>,
    /// The right-click menu shown last (its position) and whether Shift was held when it opened.
    menu_seen: Option<Pos2>,
    /// Frame in which the confirmation window closed: its key (Enter / Esc) must not act again in a second
    /// pass of the same frame.
    confirm_closed: u64,
    menu_shift: bool,
    /// A folder was opened (command line, second start, drop): Manage opens there on the next frame.
    pending_dir: Option<PathBuf>,
    /// Manage shows the focused picture (Info or Filmstrip), so it is decoded
    manage_need: bool,
    /// result of Copy picture (worker thread)
    copy_rx: Option<Receiver<bool>>,
    manage: Option<crate::manage::Manage>,
    repaint: std::sync::Arc<std::sync::Mutex<Option<egui::Context>>>,
}

impl ImgApp {
    pub fn new(cc: &eframe::CreationContext<'_>, st: Settings, loader: Loader, first: Option<PathBuf>, open_rx: Receiver<(PathBuf, Option<Monitor>)>, repaint: std::sync::Arc<std::sync::Mutex<Option<egui::Context>>>) -> ImgApp {
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let mut a = ImgApp {
            st,
            loader,
            icons: HashMap::new(),
            icon_k: 0,
            folder: Vec::new(),
            folder_of: None,
            px_known: HashMap::new(),
            folder_rx: None,
            current: None,
            shown_path: None,
            entries: HashMap::new(),
            view: View::default(),
            fullscreen: false,
            options: false,
            opt_page: 0,
            wheel_acc: 0.0,
            open_rx,
            title: String::new(),
            styled: None,
            dark_title: None,
            save_at: None,
            step_click: 0,
            quick: None,
            quick_rx: None,
            frames: 0,
            message: None,
            last_dir: None,
            manage_mode: false,
            batch_mode: false,
            dups_mode: false,
            dups: None,
            batch: None,
            file_ask: None,
            file_rx: None,
            undo_files: None,
            last_undo: 0,
            menu: None,
            menu_cmd: None,
            pending_manage_act: None,
            cache_used: None,
            cache_used_val: None,
            cache_mb_open: None,
            cache_win: None,
            pending_dir: None,
            confirm: None,
            menu_seen: None,
            confirm_closed: u64::MAX,
            menu_shift: false,
            manage_need: false,
            copy_rx: None,
            manage: None,
            repaint,
        };
        match first {
            Some(p) => a.open(p),
            None => {
                // started without a file: Manage in the last folder (or Pictures)
                let dir = a.st.last_dir.clone().filter(|d| d.is_dir()).or_else(|| platform::places().into_iter().find(|p| p.0 == "Pictures").map(|p| p.1));
                if let Some(d) = dir {
                    a.enter_manage(&cc.egui_ctx, Some(d), None);
                }
            }
        }
        a
    }

    fn enter_manage(&mut self, ctx: &egui::Context, dir: Option<PathBuf>, focus: Option<PathBuf>) {
        if self.manage.is_none() {
            let th = crate::thumbs::Thumbs::new(2, self.repaint.clone());
            let mut m = crate::manage::Manage::new(th, ctx);
            m.thumb = self.st.thumb;
            m.tile = self.st.tile;
            m.film = self.st.film;
            m.dsize = self.st.dsize;
            m.cols_w = self.st.cols;
            m.sort = self.st.sort;
            m.view = [crate::manage::ViewMode::Thumbnails, crate::manage::ViewMode::Details, crate::manage::ViewMode::Tiles, crate::manage::ViewMode::Filmstrip][self.st.mview as usize % 4];
            m.tree_w = self.st.tree_w;
            self.manage = Some(m);
        }
        let dir = dir.or_else(|| self.current.as_ref().and_then(|c| c.parent()).map(|d| d.to_path_buf())).or_else(|| self.st.last_dir.clone());
        if let (Some(m), Some(d)) = (self.manage.as_mut(), dir) {
            m.open_dir(d, focus.or_else(|| self.current.clone()), ctx);
        }
        self.manage_mode = true;
        self.batch_mode = false;
        self.dups_mode = false;
        self.fullscreen = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        self.update_wanted();
    }

    /// Copies the current picture (decoded again, with the colour conversion) to the clipboard.
    /// Decoding a large picture takes a while, so it runs on a worker thread; the result shows in the status bar.
    fn copy_image(&mut self) {
        let Some(c) = self.current.clone() else { return };
        let ext = c.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let rot = self.view.rot % 4;
        let (tx, rx) = std::sync::mpsc::channel();
        let repaint = self.repaint.clone();
        std::thread::spawn(move || {
            let ok = std::panic::catch_unwind(|| {
                std::fs::read(&c).ok().and_then(|d| crate::decode::decode(&d, &ext).ok()).map(|p| {
                    let img = if rot != 0 { crate::decode::orient(&p.image, [1, 6, 3, 8][rot as usize]) } else { p.image };
                    platform::copy_image(&img)
                }) == Some(true)
            })
            .unwrap_or(false);
            let _ = tx.send(ok);
            if let Some(c) = repaint.lock().unwrap().as_ref() {
                c.request_repaint();
            }
        });
        self.copy_rx = Some(rx);
        self.flash("Copying the picture…");
    }

    fn copy_path(&mut self) {
        if let Some(c) = &self.current {
            let ok = platform::copy_text(&c.to_string_lossy());
            self.flash(if ok { "Path copied" } else { "Could not copy the path" });
        }
    }

    /// View / Manage / Batch / Duplicates switch at the right end of the top bar (left of the Info button):
    /// the mode clicked, 0 View, 1 Manage, 2 Batch.
    fn mode_tabs(&mut self, ui: &mut egui::Ui, right: f32, y: f32) -> Option<u8> {
        let t = self.theme();
        let font = FontId::proportional(13.5);
        let mut x = right;
        let mut res = None;
        let cur = if !self.manage_mode { 0 } else if self.dups_mode { 3 } else if self.batch_mode { 2 } else { 1 };
        let batch_label = match self.batch.as_ref().and_then(|b| b.progress()) {
            Some((d, n)) => format!("Batch {}/{}", d, n),
            None => "Batch".to_string(),
        };
        let dups_label = match self.dups.as_ref().and_then(|d| d.progress()) {
            Some(k) => format!("Duplicates {}%", k),
            None => "Duplicates".to_string(),
        };
        for (label, manage) in [(dups_label.as_str(), 3u8), (batch_label.as_str(), 2), ("Manage", 1), ("View", 0)] {
            let g = ui.painter().layout_no_wrap(label.to_string(), font.clone(), t.text);
            let w = g.size().x + 20.0;
            x -= w;
            let r = Rect::from_min_size(pos2(x, y), vec2(w, TOP_H));
            let resp = ui.interact(r, egui::Id::unique(("mode", manage)), Sense::click());
            let active = cur == manage;
            if resp.hovered() && !active {
                ui.painter().rect_filled(r.shrink2(vec2(2.0, 3.0)), CornerRadius::same(3), t.hover);
            }
            let col = if active { self.accent() } else { t.text };
            ui.painter().galley(pos2(r.center().x - g.size().x / 2.0, r.center().y - g.size().y / 2.0), g, col);
            if active {
                ui.painter().rect_filled(Rect::from_min_size(pos2(r.left() + 8.0, r.bottom() - 3.0), vec2(w - 16.0, 2.0)), CornerRadius::ZERO, self.accent());
            }
            if resp.clicked() && !active {
                res = Some(manage);
            }
        }
        res
    }

    fn theme(&self) -> &'static Theme {
        &THEMES[self.st.theme]
    }
    fn accent(&self) -> Color32 {
        ACCENTS[self.st.accent].1
    }

    fn open(&mut self, p: PathBuf) {
        let p = full_path(&resolve_link(p));
        if p.is_dir() {
            self.pending_dir = Some(p);
            return;
        }
        let dir = p.parent().map(|d| d.to_path_buf());
        if dir != self.folder_of {
            self.folder.clear();
            self.folder_of = None;
            self.folder_rx = None;
        }
        self.last_dir = dir;
        self.set_current(p);
    }

    /// A file or folder handed over by another start of the program (opened in the Explorer): a picture is shown
    /// in View whatever mode is on screen, a folder opens in Manage.
    fn open_from_outside(&mut self, p: PathBuf) {
        self.open(p);
        if self.pending_dir.is_none() {
            self.menu = None;
            if let Some(d) = self.dups.as_mut() {
                d.menu = None;
            }
            self.manage_mode = false;
            self.update_wanted();
        }
    }

    fn set_current(&mut self, p: PathBuf) {
        if self.current.as_ref() != Some(&p) {
            self.current = Some(p);
            // every picture starts 1:1, or shrunk to the window when it does not fit
            self.view = View::default();
        }
        self.update_wanted();
    }

    fn index(&self) -> Option<usize> {
        let c = self.current.as_ref()?;
        self.folder.iter().position(|p| p == c)
    }

    fn step(&mut self, d: i64) {
        if self.folder.is_empty() {
            return;
        }
        let n = self.folder.len() as i64;
        let i = match self.index() {
            Some(i) => i as i64,
            None => return,
        };
        let j = (i + d).clamp(0, n - 1);
        if j != i {
            let p = self.folder[j as usize].clone();
            self.set_current(p);
        }
    }

    fn go_to(&mut self, j: usize) {
        if let Some(p) = self.folder.get(j).cloned() {
            self.set_current(p);
        }
    }

    /// Current first, then the neighbours; everything else is released.
    /// Manage decodes the focused picture only when it is shown (Info panel or Filmstrip): moving through a
    /// folder of large pictures must not decode every one of them.
    fn manage_needs_picture(&self) -> bool {
        !self.batch_mode && (self.st.info || self.manage.as_ref().map(|m| m.view == crate::manage::ViewMode::Filmstrip).unwrap_or(false))
    }

    fn update_wanted(&mut self) {
        let mut want: Vec<PathBuf> = Vec::new();
        if let Some(c) = &self.current {
            if !self.manage_mode || self.manage_needs_picture() {
                want.push(c.clone());
            }
        }
        // neighbours: the next one always, the previous one and the one after next only while all of them
        // together stay under PRELOAD_PIXELS (big pictures would fill the graphics memory, on a notebook the RAM)
        let mut caps: HashMap<PathBuf, u64> = HashMap::new();
        if self.st.preload && !self.manage_mode {
            if let Some(i) = self.index() {
                let mut used = 0u64;
                for (k, d) in [1i64, -1, 2].into_iter().enumerate() {
                    let j = i as i64 + d;
                    if j < 0 || j as usize >= self.folder.len() {
                        continue;
                    }
                    let p = self.folder[j as usize].clone();
                    let known = self.px_known.get(&p).copied();
                    if k > 0 {
                        // the sizes of the nearer neighbours must be known first (they come with their decoding)
                        if want.iter().skip(1).any(|q| !self.px_known.contains_key(q)) {
                            break;
                        }
                        let cap = PRELOAD_PIXELS.saturating_sub(used);
                        match known {
                            Some(px) if px > cap => continue,
                            Some(_) => {}
                            None => {
                                caps.insert(p.clone(), cap);
                            }
                        }
                    }
                    used += known.unwrap_or(0);
                    want.push(p);
                }
            }
        }
        // keep what is on screen until the new picture is ready
        let mut keep = want.clone();
        if let Some(s) = &self.shown_path {
            keep.push(s.clone());
        }
        self.entries.retain(|k, _| keep.contains(k));
        let missing: Vec<PathBuf> = want.into_iter().filter(|p| !self.entries.contains_key(p)).collect();
        caps.retain(|p, _| missing.contains(p));
        self.loader.want(missing, caps);
    }

    fn receive(&mut self, ctx: &egui::Context) {
        let done = self.loader.take();
        let any = !done.is_empty();
        for l in done {
            if self.px_known.len() > 20_000 {
                self.px_known.clear();
            }
            // a file that failed counts as 0, so it does not hold the other neighbours back
            self.px_known.insert(l.path.clone(), l.pixels);
            if l.skipped {
                continue;
            }
            let e = match l.result {
                Err(e) => Entry::Failed(e),
                Ok(p) => {
                    let name = l.path.to_string_lossy().to_string();
                    let is_anim = p.anim.is_some();
                    let levels = p
                        .levels
                        .into_iter()
                        .map(|(w, h, ts)| Level {
                            w,
                            h,
                            tiles: ts.into_iter().map(|t| (Tile0 { x: t.x, y: t.y, w: t.w, h: t.h }, ctx.load_texture(&name, t.img, tex_opts(is_anim)))).collect(),
                        })
                        .collect();
                    let anim = p.anim.map(|a| AnimState { next_at: 0.0, player: loader::Player::new(a, ctx.clone()), frame: 0, playing: true, target: None });
                    Entry::Ready(Shown { bytes: l.bytes, modified: l.modified, format: p.format, detail: p.detail, levels, anim, real_size: p.real_size, icc: p.icc, exif: p.exif })
                }
            };
            self.entries.insert(l.path, e);
        }
        if let Some(c) = &self.current {
            if self.entries.contains_key(c) && self.shown_path.as_ref() != Some(c) {
                if let Some(Entry::Ready(s)) = self.entries.get_mut(c) {
                    if let Some(a) = &mut s.anim {
                        a.next_at = 0.0;
                    }
                }
                self.shown_path = Some(c.clone());
                self.update_wanted();
            }
        }
        // sizes are known now: the neighbours may change (preload limit)
        if any {
            self.update_wanted();
        }
        // list the folder once the first picture is on screen (or failed)
        if self.folder_of.is_none() && self.folder_rx.is_none() && self.shown_path.is_some() {
            if let Some(dir) = self.current.as_ref().and_then(|c| c.parent()).map(|d| d.to_path_buf()) {
                let (tx, rx) = std::sync::mpsc::channel();
                let ctx = ctx.clone();
                let (col, desc) = self.st.sort;
                std::thread::spawn(move || {
                    // the same order as in Manage (sizes from the headers are not known here: by name instead)
                    let mut v: Vec<(PathBuf, String, u64, Option<SystemTime>)> = std::fs::read_dir(&dir)
                        .map(|rd| {
                            rd.filter_map(|e| e.ok())
                                .filter(|e| e.file_type().map(|t| !t.is_dir()).unwrap_or(false))
                                .map(|e| {
                                    let m = e.metadata().ok();
                                    let p = e.path();
                                    let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                                    (p, name, m.as_ref().map(|m| m.len()).unwrap_or(0), m.and_then(|m| m.modified().ok()))
                                })
                                .filter(|x| x.0.extension().map(|e| is_supported_ext(&e.to_string_lossy().to_lowercase())).unwrap_or(false))
                                .collect()
                        })
                        .unwrap_or_default();
                    let ext = |p: &Path| p.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
                    v.sort_by(|a, b| {
                        let name = natural_cmp(&a.1, &b.1);
                        let o = match col {
                            1 => a.2.cmp(&b.2),
                            2 => natural_cmp(&ext(&a.0), &ext(&b.0)),
                            4 => a.3.cmp(&b.3),
                            _ => name,
                        }
                        .then(name);
                        if desc { o.reverse() } else { o }
                    });
                    let v: Vec<PathBuf> = v.into_iter().map(|x| x.0).collect();
                    let _ = tx.send((dir, v));
                    ctx.request_repaint();
                });
                self.folder_rx = Some(rx);
            }
        }
        if let Some(rx) = &self.folder_rx {
            if let Ok((dir, list)) = rx.try_recv() {
                self.folder = list;
                self.folder_of = Some(dir);
                self.folder_rx = None;
                if let Some(c) = &self.current {
                    if !self.folder.contains(c) {
                        self.folder.push(c.clone());
                    }
                }
                self.update_wanted();
            }
        }
    }

    /// Delete in View. Only the picture that is on screen (or that could not be decoded): right after a step the
    /// previous picture is still shown, and deleting the one being loaded would delete a file nobody has seen.
    fn delete_current(&mut self) {
        let Some(c) = self.current.clone() else { return };
        if !self.current_is_visible() {
            return;
        }
        if !platform::has_recycle_bin(&c) {
            // no Recycle Bin on this drive: Delete would be permanent, so ask as for Shift+Delete
            self.confirm = Some((vec![c], false, false, true));
            return;
        }
        self.delete_file(c, false);
    }

    /// The current picture is what the user sees: shown, or its error message is shown.
    fn current_is_visible(&self) -> bool {
        match &self.current {
            Some(c) => self.shown_path.as_ref() == Some(c) || matches!(self.entries.get(c), Some(Entry::Failed(_))),
            None => false,
        }
    }

    /// View: deletes a picture (Recycle Bin or for good) and shows the next one.
    fn delete_file(&mut self, c: PathBuf, permanent: bool) {
        let ok = if permanent { std::fs::remove_file(&c).is_ok() } else { platform::move_to_trash(&c) };
        if !ok {
            self.flash(if permanent { "Could not delete the file" } else { "Could not move the file to the Recycle Bin" });
            return;
        }
        let i = self.index();
        self.folder.retain(|p| p != &c);
        self.entries.remove(&c);
        if self.shown_path.as_ref() == Some(&c) {
            self.shown_path = None;
        }
        match i {
            Some(i) if !self.folder.is_empty() => {
                let j = i.min(self.folder.len() - 1);
                self.current = None;
                self.go_to(j);
            }
            _ => {
                self.current = None;
                self.update_wanted();
            }
        }
    }

    fn flash(&mut self, s: &str) {
        self.message = Some((s.to_string(), f64::MAX));
    }

    fn shown(&self) -> Option<&Shown> {
        match self.shown_path.as_ref().and_then(|p| self.entries.get(p)) {
            Some(Entry::Ready(s)) => Some(s),
            _ => None,
        }
    }

    /// Size of what is drawn (the mipmap sheet when it is on), before rotation.
    fn content_size(&self) -> Option<(f32, f32)> {
        let s = self.shown()?;
        let l0 = &s.levels[0];
        if self.view.mips && s.levels.len() > 1 {
            let w = l0.w + s.levels[1].w;
            Some((w as f32, l0.h as f32))
        } else {
            Some((l0.w as f32, l0.h as f32))
        }
    }

    fn fit_zoom(&self, view: Vec2) -> f32 {
        let Some((w, h)) = self.content_size() else { return 1.0 };
        let (w, h) = if self.view.rot % 2 == 1 { (h, w) } else { (w, h) };
        let z = (view.x / w).min(view.y / h);
        if self.view.stretch { z } else { z.min(1.0) }
    }

    fn cur_zoom(&self, view: Vec2) -> f32 {
        if self.view.fit { self.fit_zoom(view) } else { self.view.zoom }
    }

    fn zoom_to(&mut self, z: f32, anchor: Option<Pos2>, view_rect: Rect, ppp: f32) {
        let vs = view_rect.size() * ppp;
        let z0 = self.cur_zoom(vs);
        let z = z.clamp(0.01, 64.0);
        let vc = view_rect.center().to_vec2() * ppp;
        let c = anchor.map(|a| a.to_vec2() * ppp).unwrap_or(vc);
        let center = vc + self.view.off;
        let p = (c - center) / z0;
        let nc = c - p * z;
        self.view.off = nc - vc;
        self.view.zoom = z;
        self.view.fit = false;
    }

    fn zoom_step(&mut self, dir: i32, anchor: Option<Pos2>, view_rect: Rect, ppp: f32) {
        let z0 = self.cur_zoom(view_rect.size() * ppp);
        let z = if dir > 0 { ZOOMS.iter().copied().find(|&z| z > z0 * 1.001).unwrap_or(64.0) } else { ZOOMS.iter().rev().copied().find(|&z| z < z0 * 0.999).unwrap_or(0.01) };
        self.zoom_to(z, anchor, view_rect, ppp);
    }

    fn apply_style(&mut self, ctx: &egui::Context) {
        if self.styled == Some((self.st.theme, self.st.accent)) {
            return;
        }
        self.styled = Some((self.st.theme, self.st.accent));
        let t = self.theme();
        let acc = self.accent();
        let mut v = if t.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        v.panel_fill = t.bg;
        v.window_fill = t.panel;
        v.extreme_bg_color = t.bar;
        v.override_text_color = Some(t.text);
        v.selection.bg_fill = acc;
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        v.hyperlink_color = acc;
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open, &mut v.widgets.noninteractive] {
            w.corner_radius = CornerRadius::same(3);
            w.bg_stroke = Stroke::NONE;
        }
        v.widgets.inactive.bg_fill = t.hover;
        v.widgets.inactive.weak_bg_fill = t.hover;
        v.widgets.hovered.bg_fill = t.line;
        v.widgets.hovered.weak_bg_fill = t.line;
        v.widgets.active.bg_fill = acc;
        v.widgets.active.weak_bg_fill = acc;
        v.widgets.inactive.fg_stroke = Stroke::new(1.0, t.text);
        v.widgets.hovered.fg_stroke = Stroke::new(1.0, t.text);
        v.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        ctx.all_styles_mut(|s| {
            s.visuals = v.clone();
            s.text_styles.insert(egui::TextStyle::Body, FontId::proportional(14.0));
            s.text_styles.insert(egui::TextStyle::Button, FontId::proportional(14.0));
            s.spacing.item_spacing = vec2(8.0, 8.0);
            s.spacing.interact_size.y = 22.0;
        });
    }

    fn ensure_icons(&mut self, ctx: &egui::Context) {
        let k = (ctx.pixels_per_point().round() as usize).max(1);
        if k == self.icon_k {
            return;
        }
        self.icon_k = k;
        self.icons.clear();
        for i in icons::ALL {
            let img = icons::render(i, k);
            self.icons.insert(i, ctx.load_texture(format!("icon{:?}", i), img, TextureOptions::NEAREST));
        }
    }

    /// Toolbar button; returns true when clicked.
    fn icon_button(&self, ui: &mut egui::Ui, x: &mut f32, y: f32, icon: Icon, active: bool, tip: &str, enabled: bool) -> bool {
        let ppp = ui.ctx().pixels_per_point();
        let r = Rect::from_min_size(pos2(*x, y), vec2(32.0, TOP_H));
        *x += 32.0;
        let resp = ui.interact(r, egui::Id::unique(("btn", icon)), if enabled { Sense::click() } else { Sense::hover() });
        let t = self.theme();
        if resp.hovered() && enabled {
            ui.painter().rect_filled(r.shrink2(vec2(2.0, 3.0)), CornerRadius::same(3), t.hover);
        }
        let col = if !enabled {
            t.icon.gamma_multiply(0.35)
        } else if active {
            self.accent()
        } else {
            t.icon
        };
        if let Some(tex) = self.icons.get(&icon) {
            let side = (16 * self.icon_k) as f32 / ppp;
            let c = r.center();
            let min = pos2(((c.x - side / 2.0) * ppp).round() / ppp, ((c.y - side / 2.0) * ppp).round() / ppp);
            ui.painter().image(tex.id(), Rect::from_min_size(min, vec2(side, side)), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), col);
        }
        let resp = resp.on_hover_text(tip);
        enabled && resp.clicked()
    }

    fn separator(&self, ui: &egui::Ui, x: &mut f32, y: f32) {
        let ppp = ui.ctx().pixels_per_point();
        let xx = ((*x + 4.0) * ppp).round() / ppp + 0.5 / ppp;
        ui.painter().line_segment([pos2(xx, y + 8.0), pos2(xx, y + TOP_H - 8.0)], Stroke::new(1.0 / ppp, self.theme().line));
        *x += 9.0;
    }

    fn draw_picture(&self, ui: &egui::Ui, view_rect: Rect) {
        let Some(s) = self.shown() else { return };
        let ppp = ui.ctx().pixels_per_point();
        let vs = view_rect.size() * ppp;
        let z = self.cur_zoom(vs);
        let Some((cw, ch)) = self.content_size() else { return };
        let rot = self.view.rot % 4;
        let (dw, dh) = if rot % 2 == 1 { (ch, cw) } else { (cw, ch) };
        let center = view_rect.center().to_vec2() * ppp + self.view.off;
        let tl = pos2((center.x - dw * z / 2.0).round(), (center.y - dh * z / 2.0).round());
        let map = |u: f32, v: f32| -> Pos2 {
            let (x, y) = match rot {
                1 => (ch - v, u),
                2 => (cw - u, ch - v),
                3 => (v, cw - u),
                _ => (u, v),
            };
            pos2((tl.x + x * z) / ppp, (tl.y + y * z) / ppp)
        };
        let painter = ui.painter().with_clip_rect(view_rect);
        let draw_level = |lv: &Level, ox: f32, oy: f32| {
            for (t, tex) in &lv.tiles {
                let (x0, y0, x1, y1) = (ox + t.x as f32, oy + t.y as f32, ox + (t.x + t.w) as f32, oy + (t.y + t.h) as f32);
                let mut m = Mesh::with_texture(tex.id());
                let w = Color32::WHITE;
                for (p, uv) in [(map(x0, y0), pos2(0.0, 0.0)), (map(x1, y0), pos2(1.0, 0.0)), (map(x1, y1), pos2(1.0, 1.0)), (map(x0, y1), pos2(0.0, 1.0))] {
                    m.vertices.push(egui::epaint::Vertex { pos: p, uv, color: w });
                }
                m.add_triangle(0, 1, 2);
                m.add_triangle(0, 2, 3);
                painter.add(egui::Shape::mesh(m));
            }
        };
        draw_level(&s.levels[0], 0.0, 0.0);
        if self.view.mips && s.levels.len() > 1 {
            let x = s.levels[0].w as f32;
            let mut y = 0.0;
            for lv in &s.levels[1..] {
                draw_level(lv, x, y);
                y += lv.h as f32;
            }
        }
    }

    fn status_text(&self, ui: &egui::Ui, view_rect: Rect) -> Vec<String> {
        let mut parts = Vec::new();
        if let (Some(i), n) = (self.index(), self.folder.len()) {
            if n > 0 {
                parts.push(format!("{}/{}", i + 1, n));
            }
        }
        let Some(cur) = &self.current else {
            parts.push("Drop a picture here or press Ctrl+O".into());
            return parts;
        };
        parts.push(cur.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
        match self.entries.get(cur) {
            None => parts.push("Loading…".into()),
            Some(Entry::Failed(e)) => parts.push(e.clone()),
            Some(Entry::Ready(s)) => {
                parts.push(size_text(s.bytes));
                let l0 = &s.levels[0];
                parts.push(format!("{}×{} {}", l0.w, l0.h, s.format));
                if !s.detail.is_empty() {
                    parts.push(s.detail.clone());
                }
                if let Some(t) = s.modified.and_then(platform::local_time) {
                    parts.push(format!("Modified {:02}.{:02}.{} {:02}:{:02}:{:02}", t.2, t.1, t.0, t.3, t.4, t.5));
                }
                if self.shown_path.as_ref() == Some(cur) {
                    let z = self.cur_zoom(view_rect.size() * ui.ctx().pixels_per_point());
                    parts.push(format!("{}%", (z * 100.0).round()));
                    if self.view.rot % 4 != 0 {
                        parts.push(format!("Rotated {}°", self.view.rot % 4 * 90));
                    }
                    if let Some(a) = &s.anim {
                        parts.push(format!("Frame {}/{}{}", a.frame + 1, a.player.len(), if a.playing { "" } else { " (paused)" }));
                    }
                }
            }
        }
        parts
    }

    fn info_rect(&self, view_rect: Rect) -> Rect {
        Rect::from_min_max(pos2((view_rect.right() - self.st.info_w.min(view_rect.width() - 200.0).max(220.0)).max(view_rect.left()), view_rect.top()), view_rect.max)
    }

    fn info_ui(&mut self, ctx: &egui::Context, view_rect: Rect) {
        // a big picture takes a while to decode: what the headers say is shown at once
        if let Some(cur) = self.current.clone() {
            if !matches!(self.entries.get(&cur), Some(Entry::Ready(_))) {
                if let Some((p, rx)) = &self.quick_rx {
                    if let Ok(q) = rx.try_recv() {
                        self.quick = Some((p.clone(), q));
                        self.quick_rx = None;
                    }
                }
                let have = self.quick.as_ref().is_some_and(|q| q.0 == cur) || self.quick_rx.as_ref().is_some_and(|q| q.0 == cur);
                if !have {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let (p, c) = (cur.clone(), ctx.clone());
                    std::thread::spawn(move || {
                        if tx.send(loader::quick_info(&p)).is_ok() {
                            c.request_repaint();
                        }
                    });
                    self.quick_rx = Some((cur, rx));
                }
            }
        }
        let t = self.theme();
        let r = self.info_rect(view_rect);
        let mut rows: Vec<(&str, Vec<(String, String)>)> = Vec::new();
        if let Some(cur) = &self.current {
            let mut file = vec![("Name".to_string(), cur.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())];
            if let Some(d) = cur.parent() {
                file.push(("Folder".into(), d.to_string_lossy().to_string()));
            }
            if let Some(Entry::Ready(s)) = self.entries.get(cur) {
                file.push(("Size".into(), format!("{} ({} bytes)", size_text(s.bytes), group(s.bytes))));
                if let Some(tm) = s.modified.and_then(platform::local_time) {
                    file.push(("Modified".into(), format!("{:02}.{:02}.{} {:02}:{:02}:{:02}", tm.2, tm.1, tm.0, tm.3, tm.4, tm.5)));
                }
                rows.push(("File", file));
                let l0 = &s.levels[0];
                let mut pic = Vec::new();
                let (w, h) = s.real_size.unwrap_or((l0.w, l0.h));
                pic.push(("Dimensions".into(), format!("{} × {} ({:.1} MP)", w, h, w as f64 * h as f64 / 1e6)));
                if s.real_size.is_some() {
                    pic.push(("Shown".into(), format!("{} × {} preview", l0.w, l0.h)));
                }
                pic.push(("Format".into(), if s.detail.is_empty() { s.format.to_string() } else { format!("{}, {}", s.format, s.detail) }));
                if let Some((name, conv)) = &s.icc {
                    pic.push(("Color profile".into(), if *conv { format!("{} (converted to sRGB)", name) } else { name.clone() }));
                }
                if let Some(a) = &s.anim {
                    let total: u32 = a.player.delays.iter().sum();
                    pic.push(("Animation".into(), format!("{} frames, {:.1} s", a.player.len(), total as f64 / 1000.0)));
                }
                rows.push(("Picture", pic));
                if !s.exif.is_empty() {
                    rows.push(("Camera", s.exif.clone()));
                }
            } else if let Some((_, q)) = self.quick.as_ref().filter(|q| &q.0 == cur) {
                file.push(("Size".into(), format!("{} ({} bytes)", size_text(q.bytes), group(q.bytes))));
                if let Some(tm) = q.modified.and_then(platform::local_time) {
                    file.push(("Modified".into(), format!("{:02}.{:02}.{} {:02}:{:02}:{:02}", tm.2, tm.1, tm.0, tm.3, tm.4, tm.5)));
                }
                rows.push(("File", file));
                let mut pic = Vec::new();
                if let Some((w, h)) = q.size {
                    pic.push(("Dimensions".into(), format!("{} × {} ({:.1} MP)", w, h, w as f64 * h as f64 / 1e6)));
                }
                if let Some(f) = q.format {
                    pic.push(("Format".into(), f.to_string()));
                }
                if let Some((name, conv)) = &q.icc {
                    pic.push(("Color profile".into(), if *conv { format!("{} (converted to sRGB)", name) } else { name.clone() }));
                }
                if !pic.is_empty() {
                    rows.push(("Picture", pic));
                }
                if !q.exif.is_empty() {
                    rows.push(("Camera", q.exif.clone()));
                }
            } else {
                rows.push(("File", file));
            }
        }
        egui::Area::new(egui::Id::unique("info")).order(egui::Order::Middle).constrain(false).fixed_pos(r.min).show(ctx, |ui| {
            // the panel takes the clicks, so they do not reach the picture
            let _ = ui.allocate_rect(r, Sense::click_and_drag());
            // the left edge can be dragged to make the panel wider or narrower
            // inside the panel only, so it never covers the scroll bar of the grid next to it
            let edge = Rect::from_min_max(pos2(r.left(), r.top()), pos2(r.left() + 6.0, r.bottom()));
            let er = ui.interact(edge, egui::Id::unique("info_edge"), Sense::drag());
            if er.hovered() || er.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if er.dragged() {
                let maxw = (ui.ctx().content_rect().width() - 300.0).max(220.0);
                self.st.info_w = (self.st.info_w - er.drag_delta().x).clamp(220.0, maxw.min(900.0));
            }
            if er.drag_stopped() {
                self.st.save();
            }
            ui.painter().rect_filled(r, CornerRadius::ZERO, t.panel);
            let inner = r.shrink2(vec2(14.0, 10.0));
            let mut cu = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)));
            cu.set_clip_rect(r);
            egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("info_scroll").show(&mut cu, |cu| {
                if rows.is_empty() {
                    cu.label(egui::RichText::new("No picture").color(t.dim));
                }
                for (title, items) in &rows {
                    cu.add_space(4.0);
                    cu.label(egui::RichText::new(*title).size(15.0).color(t.text));
                    egui::Grid::new(("info_grid", *title)).num_columns(2).spacing(vec2(12.0, 4.0)).min_col_width(84.0).show(cu, |g| {
                        for (k, v) in items {
                            // labels sit on the first line of a value that wraps to several lines
                            g.with_layout(egui::Layout::top_down(egui::Align::Min), |u| u.label(egui::RichText::new(k).size(12.5).color(t.dim)));
                            if k == "Folder" {
                                // paths break after a separator, not in the middle of a folder name
                                let maxw = (r.width() - 28.0 - 84.0 - 12.0 - 8.0).max(80.0);
                                let font = FontId::proportional(12.5);
                                let (mut text, mut line_w) = (String::new(), 0.0f32);
                                for seg in v.split_inclusive(['\\', '/']) {
                                    let w = g.painter().layout_no_wrap(seg.to_string(), font.clone(), t.text).size().x;
                                    if line_w > 0.0 && line_w + w > maxw {
                                        text.push('\n');
                                        line_w = 0.0;
                                    }
                                    text.push_str(seg);
                                    line_w += w;
                                }
                                g.with_layout(egui::Layout::top_down(egui::Align::Min), |u| u.add(egui::Label::new(egui::RichText::new(text).size(12.5).color(t.text)).wrap()));
                            } else {
                                g.with_layout(egui::Layout::top_down(egui::Align::Min), |u| u.add(egui::Label::new(egui::RichText::new(v).size(12.5).color(t.text)).wrap()));
                            }
                            g.end_row();
                        }
                    });
                    cu.add_space(8.0);
                }
            });
        });
    }

    /// Files dragged inside the program were let go on a folder: move or copy them (Explorer rules).
    fn start_drop(&mut self, paths: Vec<PathBuf>, dest: PathBuf, ctx: &egui::Context) {
        let m = ctx.input(|i| i.modifiers);
        match crate::fileops::plan(&paths, &dest, m.shift, m.ctrl || m.command) {
            Err(e) => self.flash(&e),
            Ok(plan) if plan.steps.is_empty() => {}
            Ok(plan) if plan.existing > 0 => {
                let n = plan.existing;
                let dname = dest.file_name().map(|d| d.to_string_lossy().to_string()).unwrap_or_else(|| dest.to_string_lossy().to_string());
                // on a drive without a Recycle Bin the replaced files cannot come back
                let old = if platform::has_recycle_bin(&dest) { "go to the Recycle Bin" } else { "are deleted for good" };
                let lines = vec![
                    format!("{} {} already in \u{201C}{}\u{201D}.", n, if n == 1 { "item is" } else { "items are" }, dname),
                    format!("Replace (the old ones {}), skip, or keep both?", old),
                ];
                self.file_ask = Some((crate::dialog::Choice::new("Items already exist", lines, vec!["Replace", "Skip", "Keep both", "Cancel"], 2), plan));
            }
            Ok(plan) => self.run_file_ops(plan, crate::fileops::Existing::KeepBoth, ctx),
        }
    }

    fn run_file_ops(&mut self, plan: crate::fileops::Plan, existing: crate::fileops::Existing, ctx: &egui::Context) {
        let (tx, rx) = std::sync::mpsc::channel();
        let c = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::fileops::run(plan, existing));
            c.request_repaint();
        });
        self.file_rx = Some(rx);
        self.flash("Working…");
    }

    /// Ctrl+Z: the last move / copy, or the last batch rename.
    fn undo_last(&mut self, ctx: &egui::Context) {
        match self.last_undo {
            1 => {
                if let Some(done) = self.undo_files.take() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let c = ctx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(crate::fileops::undo(done));
                        c.request_repaint();
                    });
                    self.file_rx = Some(rx);
                }
            }
            2 => {
                if let Some(b) = self.batch.as_mut() {
                    b.undo_rename(ctx);
                }
            }
            _ => self.flash("Nothing to undo"),
        }
        self.last_undo = 0;
    }

    /// The question about existing files, and the end of a move / copy.
    fn file_ops_ui(&mut self, ctx: &egui::Context) {
        let t = self.theme();
        let acc = self.accent();
        if let Some((c, _)) = self.file_ask.as_mut() {
            if let Some(a) = c.ui(ctx, t, acc) {
                let (_, plan) = self.file_ask.take().unwrap();
                self.confirm_closed = ctx.cumulative_frame_nr();
                if a < 3 {
                    let ex = [crate::fileops::Existing::Replace, crate::fileops::Existing::Skip, crate::fileops::Existing::KeepBoth][a];
                    self.run_file_ops(plan, ex, ctx);
                }
            }
        }
        if let Some(o) = self.file_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.file_rx = None;
            self.flash(&o.message());
            if !o.undo && !o.done.is_empty() {
                self.undo_files = Some(o.done);
                self.last_undo = 1;
            }
            // the tree lists its folders again (moved folders)
            if let Some(m) = self.manage.as_mut() {
                m.forget_tree();
            }
        }
    }

    /// The label at the pointer while files are dragged: what letting go would do.
    fn drop_label(&self, ctx: &egui::Context, add_rect: Option<(Rect, &str)>) {
        let Some(d) = egui::DragAndDrop::payload::<crate::manage::DragFiles>(ctx) else { return };
        let Some(p) = ctx.pointer_latest_pos() else { return };
        let n = d.0.len();
        let what = if n == 1 { d.0[0].file_name().map(|f| format!("\u{201C}{}\u{201D}", f.to_string_lossy())).unwrap_or_default() } else { format!("{} items", n) };
        let target = self.manage.as_ref().and_then(|m| m.drop_hover.clone());
        let text = match target {
            Some(dest) => {
                let m = ctx.input(|i| i.modifiers);
                let mv = crate::fileops::plan(&d.0, &dest, m.shift, m.ctrl || m.command).ok().and_then(|pl| pl.steps.first().map(|s| s.mv));
                let dn = dest.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| dest.to_string_lossy().to_string());
                match mv {
                    Some(true) => format!("Move {} to {}", what, dn),
                    Some(false) => format!("Copy {} to {}", what, dn),
                    None => format!("{} is already there", what),
                }
            }
            None if add_rect.map(|r| r.0.contains(p)).unwrap_or(false) => format!("Add {} {}", what, add_rect.unwrap().1),
            None => what,
        };
        let t = self.theme();
        egui::Area::new(egui::Id::unique("drop_label")).order(egui::Order::Tooltip).fixed_pos(p + vec2(16.0, 14.0)).interactable(false).show(ctx, |ui| {
            let g = ui.painter().layout_no_wrap(text, FontId::proportional(13.0), Color32::WHITE);
            let r = Rect::from_min_size(ui.min_rect().min, g.size() + vec2(16.0, 10.0));
            ui.painter().rect_filled(r, CornerRadius::same(4), self.accent().gamma_multiply(0.92));
            ui.painter().galley(r.min + vec2(8.0, 5.0), g, Color32::WHITE);
            let _ = t;
            ui.allocate_rect(r, Sense::hover());
        });
    }

    /// What Duplicates asked for.
    fn dups_act(&mut self, a: crate::dupsui::DAct) {
        if let crate::dupsui::DAct::View(list, p) = a {
            self.folder = list;
            self.folder_of = None;
            self.folder_rx = None;
            self.manage_mode = false;
            self.set_current(p);
            self.update_wanted();
        }
    }

    /// Duplicates: the tree, the folders to search, the pictures found and the settings (Scan), the groups
    /// (Matches), two copies (Compare).
    fn dups_frame(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, full: Rect, view_rect: Rect) {
        let t = self.theme();
        let acc = self.accent();
        if self.dups.is_none() {
            self.dups = Some(crate::dupsui::DupsUi::new(self.st.dups, self.repaint.clone()));
        }
        let dialog = self.confirm.is_some() || self.file_ask.is_some() || self.confirm_closed == ctx.cumulative_frame_nr();
        let typing = ctx.egui_wants_keyboard_input();
        let mut to_view = false;
        let mut open_dialog = false;
        if !dialog && !typing && !self.options {
            ctx.input(|i| {
                for e in &i.events {
                    if let egui::Event::Key { key, pressed: true, modifiers, repeat: false, .. } = e {
                        let c = modifiers.ctrl || modifiers.command;
                        match key {
                            Key::Tab => to_view = true,
                            Key::F10 => self.options = true,
                            Key::O if c => open_dialog = true,
                            Key::B if c => {
                                self.dups_mode = false;
                                self.batch_mode = true;
                            }
                            _ => {}
                        }
                    }
                }
            });
        } else if self.options {
            ctx.input(|i| {
                if (i.key_pressed(Key::Escape) || i.key_pressed(Key::F10)) && self.cache_win.is_none() {
                    self.options = false;
                }
            });
        }
        let keys = !self.options && !typing && !dialog && self.menu.is_none();
        let row_h = self.manage.as_ref().map(|m| (m.dsize + 6.0).max(22.0)).unwrap_or(30.0);
        let d = self.dups.as_mut().unwrap();
        d.row_h = row_h;
        let act = d.ui(ui, view_rect, self.manage.as_mut(), t, acc, keys);
        if let Some((p, _)) = d.menu.as_ref() {
            if self.menu.is_none() {
                self.menu = Some((*p, MenuKind::Dups));
            }
        }
        if let Some(m) = d.message.take() {
            self.message = Some((m, f64::MAX));
        }
        if d.widths_changed {
            d.widths_changed = false;
            self.st.dups = d.settings();
            self.st.save();
        }
        let drop_rect = d.drop_rect.filter(|_| d.tab == crate::dupsui::Tab::Scan);
        if let Some(m) = self.manage.as_mut() {
            if m.tree_w_done {
                m.tree_w_done = false;
                self.st.tree_w = m.tree_w;
                self.st.save();
            }
        }
        self.dups_act(act);
        self.drop_label(ctx, drop_rect.map(|r| (r, "to the search")));

        // top bar
        let bar = Rect::from_min_size(full.min, vec2(full.width(), TOP_H));
        ui.painter().rect_filled(bar, CornerRadius::ZERO, t.bar);
        let y = bar.top();
        let mut x = bar.left() + 4.0;
        if self.icon_button(ui, &mut x, y, Icon::Menu, self.options, "Options (F10)", true) {
            self.options = !self.options;
        }
        if self.icon_button(ui, &mut x, y, Icon::Open, false, "Open (Ctrl+O)", true) {
            open_dialog = true;
        }
        self.separator(ui, &mut x, y);
        if let Some(d) = self.dups.as_mut() {
            d.tabs_ui(ui, x + 4.0, bar, t, acc);
        }
        let mut ix = full.right() - 4.0 - 32.0;
        let _ = self.icon_button(ui, &mut ix, y, Icon::Info, false, "Info (I)", false);
        match self.mode_tabs(ui, full.right() - 4.0 - 32.0 - 6.0, y) {
            Some(0) => to_view = true,
            Some(1) => self.dups_mode = false,
            Some(2) => {
                self.dups_mode = false;
                self.batch_mode = true;
            }
            _ => {}
        }
        // status bar
        let sb = Rect::from_min_max(pos2(full.left(), full.bottom() - STATUS_H), full.max);
        ui.painter().rect_filled(sb, CornerRadius::ZERO, t.bar);
        let font = FontId::proportional(12.5);
        let line = self.dups.as_ref().map(|d| d.status()).unwrap_or_default();
        ui.painter().with_clip_rect(sb).text(pos2(sb.left() + 8.0, sb.center().y), egui::Align2::LEFT_CENTER, line, font.clone(), t.text);
        let now = ctx.input(|i| i.time);
        if self.message.as_ref().map(|m| m.1 == f64::MAX).unwrap_or(false) {
            self.message.as_mut().unwrap().1 = now + 3.0;
        }
        if let Some((m, until)) = &self.message {
            if now > *until {
                self.message = None;
            } else {
                ui.painter().text(pos2(sb.right() - 10.0, sb.center().y), egui::Align2::RIGHT_CENTER, m, font, acc);
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            }
        }
        self.menu_ui(ctx);
        if self.options {
            self.options_ui(ctx);
        }
        self.confirm_ui(ctx);
        if open_dialog {
            if let Some(p) = platform::open_dialog(self.last_dir.as_deref()) {
                self.manage_mode = false;
                self.open(p);
            }
        }
        let comparing = self.dups.as_ref().map(|d| d.tab == crate::dupsui::Tab::Compare).unwrap_or(false);
        if to_view && self.current.is_some() && !comparing {
            self.manage_mode = false;
            self.update_wanted();
        }
    }

    fn manage_frame(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, full: Rect, view_rect: Rect) {
        if self.dups_mode {
            self.dups_frame(ui, ctx, full, view_rect);
            return;
        }
        let t = self.theme();
        let acc = self.accent();
        let batch_on = self.batch_mode;
        if batch_on && self.batch.is_none() {
            self.batch = Some(crate::batch::Batch::new(self.st.batch_w, self.st.batch_set_w, self.st.queue_cols));
        }
        let info_r = if self.st.info && !batch_on { Some(self.info_rect(view_rect)) } else { None };
        // Batch: the tree and the folder (Details) on the left, the queue and the settings on the right
        let mut batch_rect = None;
        let area = match info_r {
            Some(r) => Rect::from_min_max(view_rect.min, pos2(r.left(), view_rect.bottom())),
            None if batch_on => {
                let tree_w = self.manage.as_ref().map(|m| m.tree_w).unwrap_or(240.0).min(view_rect.width() - 200.0).max(140.0);
                let folder_w = self.batch.as_ref().map(|b| b.folder_w).unwrap_or(520.0).min((view_rect.width() - tree_w - 720.0).max(260.0));
                let right = (view_rect.left() + tree_w + folder_w).min(view_rect.right() - 300.0);
                batch_rect = Some(Rect::from_min_max(pos2(right, view_rect.top()), view_rect.max));
                Rect::from_min_max(view_rect.min, pos2(right, view_rect.bottom()))
            }
            None => view_rect,
        };
        if let Some(m) = self.manage.as_mut() {
            m.force_details = batch_on;
        }
        // keys that belong to the window, not to the grid (not while a text field is being written into)
        let (mut to_view, mut open_dialog) = (false, false);
        let dialog = self.confirm.is_some() || self.file_ask.is_some() || self.confirm_closed == ctx.cumulative_frame_nr();
        let typing = ctx.egui_wants_keyboard_input();
        let mut undo = false;
        if dialog || typing {
            // the confirmation window (or the text field) has the keys
        } else if !self.options {
            ctx.input(|i| {
                for e in &i.events {
                    if let egui::Event::Key { key, pressed: true, modifiers, repeat: false, .. } = e {
                        let c = modifiers.ctrl || modifiers.command;
                        match key {
                            Key::Tab => to_view = true,
                            Key::F10 => self.options = true,
                            Key::I if !c && !batch_on => {
                                self.st.info = !self.st.info;
                                self.st.save();
                            }
                            Key::O if c => open_dialog = true,
                            Key::B if c => self.batch_mode = !self.batch_mode,
                            Key::D if c => self.dups_mode = true,
                            Key::Z if c => undo = true,
                            _ => {}
                        }
                    }
                }
            });
        } else {
            ctx.input(|i| {
                if (i.key_pressed(Key::Escape) || i.key_pressed(Key::F10)) && self.cache_win.is_none() {
                    self.options = false;
                }
            });
        }
        let keys = !self.options && !typing;
        let queue_keys = batch_on && self.batch.as_ref().map(|b| b.keys_queue).unwrap_or(false);
        if undo {
            self.undo_last(ctx);
        }
        let need = self.manage_needs_picture();
        if self.manage_need != need {
            self.manage_need = need;
            self.update_wanted();
        }
        let Some(m) = self.manage.as_mut() else { return };
        let mut act = m.ui(ui, area, t, acc, keys && self.menu.is_none() && !dialog && !queue_keys);
        let preview = m.preview;
        if let Some(a) = self.pending_manage_act.take() {
            act = a;
        }
        let dir_now = m.dir.clone();
        let status = m.status();
        let mmsg = m.message.take();
        match act {
            // Batch: Enter / double-click puts the picture into the queue
            crate::manage::Act::Open(p) if batch_on => {
                if let Some(b) = self.batch.as_mut() {
                    b.add(vec![p], None, ctx);
                }
            }
            crate::manage::Act::Drop(paths, dest) => self.start_drop(paths, dest, ctx),
            crate::manage::Act::Open(p) | crate::manage::Act::View(p) => {
                let pics = m.pictures();
                self.folder = pics;
                self.folder_of = dir_now.clone();
                self.folder_rx = None;
                self.manage_mode = false;
                self.last_dir = dir_now.clone();
                self.set_current(p);
            }
            crate::manage::Act::Focus(Some(p)) => {
                self.folder = m.pictures();
                self.folder_of = dir_now.clone();
                self.folder_rx = None;
                self.set_current(p);
            }
            crate::manage::Act::Menu(p) => self.menu = Some((p, MenuKind::Manage)),
            crate::manage::Act::TreeMenu(p) => self.menu = Some((p, MenuKind::Tree)),
            crate::manage::Act::AskDelete(files, no_bin) => self.confirm = Some((files, true, false, no_bin)),
            crate::manage::Act::Deleted(gone) => {
                self.folder.retain(|p| !gone.contains(p));
                for g in &gone {
                    self.entries.remove(g);
                }
                if self.current.as_ref().map(|c| gone.contains(c)).unwrap_or(false) {
                    self.current = m.focus_path();
                    self.update_wanted();
                }
            }
            _ => {}
        }
        if let Some(mm) = mmsg {
            self.flash(&mm);
        }
        if let Some(d) = dir_now {
            if self.st.last_dir.as_ref() != Some(&d) {
                self.st.last_dir = Some(d);
                self.st.save();
            }
        }
        if let Some(m) = self.manage.as_mut() {
            if m.tree_w_done {
                m.tree_w_done = false;
                self.st.tree_w = m.tree_w;
                self.st.save();
            }
            if m.settings_changed || (m.thumb - self.st.thumb).abs() > 0.5 {
                m.settings_changed = false;
                self.st.thumb = m.thumb;
                self.st.tile = m.tile;
                self.st.film = m.film;
                self.st.dsize = m.dsize;
                self.st.cols = m.cols_w;
                self.st.sort = m.sort;
                let delay = std::time::Duration::from_millis(800);
                self.save_at = Some(std::time::Instant::now() + delay);
                ctx.request_repaint_after(delay);
            }
            if m.busy() {
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
            }
        }

        // Batch: the queue and its settings
        if let (Some(br), Some(b)) = (batch_rect, self.batch.as_mut()) {
            b.row_h = self.manage.as_ref().map(|m| (m.dsize + 6.0).max(22.0)).unwrap_or(30.0);
            b.ui(ui, br, t, acc, keys && self.menu.is_none() && !dialog);
            if let Some(p) = b.menu_at.take() {
                self.menu = Some((p, MenuKind::Queue));
            }
            if let Some(msg) = b.message.take() {
                self.message = Some((msg, f64::MAX));
            }
            if b.widths_changed {
                b.widths_changed = false;
                self.st.batch_w = b.folder_w;
                self.st.batch_set_w = b.set_w;
                self.st.queue_cols = b.qcols;
                self.st.save();
            }
            if b.undo.is_some() && b.take_new_undo() {
                self.last_undo = 2;
            }
        }
        self.drop_label(ctx, batch_rect.map(|r| (r, "to the queue")));
        self.file_ops_ui(ctx);

        // Filmstrip: the focused picture above the strip
        if let Some(pv) = preview {
            if self.shown_path.is_some() && self.shown_path == self.current {
                self.draw_picture(ui, pv);
            } else if let Some(c) = &self.current {
                let msg = match self.entries.get(c) {
                    Some(Entry::Failed(e)) => e.as_str(),
                    _ => "Loading…",
                };
                ui.painter().text(pv.center(), egui::Align2::CENTER_CENTER, msg, FontId::proportional(15.0), t.dim);
            }
        }
        // top bar
        let bar = Rect::from_min_size(full.min, vec2(full.width(), TOP_H));
        ui.painter().rect_filled(bar, CornerRadius::ZERO, t.bar);
        let y = bar.top();
        let mut x = bar.left() + 4.0;
        if self.icon_button(ui, &mut x, y, Icon::Menu, self.options, "Options (F10)", true) {
            self.options = !self.options;
        }
        if self.icon_button(ui, &mut x, y, Icon::Open, false, "Open (Ctrl+O)", true) {
            open_dialog = true;
        }
        self.separator(ui, &mut x, y);
        let can_up = self.manage.as_ref().map(|m| m.can_go_up()).unwrap_or(false);
        if self.icon_button(ui, &mut x, y, Icon::Up, false, "Up one folder (Backspace)", can_up) {
            if let Some(m) = self.manage.as_mut() {
                m.go_up(ctx);
            }
        }
        self.separator(ui, &mut x, y);
        if self.icon_button(ui, &mut x, y, Icon::Delete, false, "Move to Recycle Bin (Delete)", cfg!(windows)) {
            if let Some(m) = self.manage.as_mut() {
                self.pending_manage_act = Some(m.menu_command("delete", ctx));
            }
        }
        // the view icons start where the folder contents start (right of the folder tree); Batch always shows Details
        if let Some(m) = self.manage.as_ref().filter(|_| !batch_on) {
            let tree_w = m.tree_w.min(area.width() - 200.0).max(140.0);
            x = x.max(area.left() + tree_w + 4.0);
        }
        if !batch_on {
            use crate::manage::ViewMode as V;
            let cur = self.manage.as_ref().map(|m| m.view).unwrap_or(V::Thumbnails);
            for (i, (mode, icon, tip)) in [(V::Thumbnails, Icon::ViewThumbs, "Thumbnails"), (V::Details, Icon::ViewDetails, "Details"), (V::Tiles, Icon::ViewTiles, "Tiles"), (V::Filmstrip, Icon::ViewFilm, "Filmstrip")].into_iter().enumerate() {
                if self.icon_button(ui, &mut x, y, icon, cur == mode, tip, true) && cur != mode {
                    if let Some(m) = self.manage.as_mut() {
                        m.view = mode;
                    }
                    self.st.mview = i as u8;
                    self.st.save();
                }
            }
        }
        let mut ix = full.right() - 4.0 - 32.0;
        if self.icon_button(ui, &mut ix, y, Icon::Info, self.st.info && !batch_on, "Info (I)", !batch_on) {
            self.st.info = !self.st.info;
            self.st.save();
        }
        match self.mode_tabs(ui, full.right() - 4.0 - 32.0 - 6.0, y) {
            Some(0) => to_view = true,
            Some(1) => self.batch_mode = false,
            Some(2) => self.batch_mode = true,
            Some(3) => self.dups_mode = true,
            _ => {}
        }

        // status bar
        let sb = Rect::from_min_max(pos2(full.left(), full.bottom() - STATUS_H), full.max);
        ui.painter().rect_filled(sb, CornerRadius::ZERO, t.bar);
        let font = FontId::proportional(12.5);
        let dir_text = self.manage.as_ref().and_then(|m| m.dir.clone()).map(|d| d.to_string_lossy().to_string()).unwrap_or_default();
        // a long path must not run under the size slider
        let left = Rect::from_min_max(sb.min, pos2(sb.right() - 12.0 - 120.0 - 70.0, sb.bottom()));
        let line = match self.batch.as_mut().filter(|_| batch_on) {
            Some(b) => format!("Folder: {}   ·   {}", status, b.status_text()),
            None => format!("{}   ·   {}", status, dir_text),
        };
        ui.painter().with_clip_rect(left).text(pos2(sb.left() + 8.0, sb.center().y), egui::Align2::LEFT_CENTER, line, font.clone(), t.text);
        // thumbnail size: a flat slider on the right of the status bar
        let mut msg_right = sb.right() - 10.0;
        if let Some(m) = self.manage.as_mut() {
            let tip = match m.view {
                crate::manage::ViewMode::Thumbnails => "Thumbnail size (Ctrl + wheel)",
                crate::manage::ViewMode::Tiles => "Picture size (Ctrl + wheel)",
                crate::manage::ViewMode::Filmstrip => "Filmstrip size (Ctrl + wheel)",
                crate::manage::ViewMode::Details => "Icon size (Ctrl + wheel)",
            };
            let (val, lo, hi, step) = m.size_mut();
            let mut v = *val;
            let tr = Rect::from_min_max(pos2(sb.right() - 12.0 - 120.0, sb.top()), pos2(sb.right() - 12.0, sb.bottom()));
            let resp = ui.interact(tr, egui::Id::unique("thumb_size"), Sense::click_and_drag()).on_hover_text(tip);
            if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.dragged() || resp.clicked()) {
                let k = ((p.x - tr.left() - 5.0) / (tr.width() - 10.0)).clamp(0.0, 1.0);
                let nv = ((lo + k * (hi - lo)) / step).round() * step;
                if nv != v {
                    v = nv;
                    *m.size_mut().0 = v;
                    m.settings_changed = true;
                }
            }
            let k = (v - lo) / (hi - lo);
            let (x0, x1, cy) = (tr.left() + 5.0, tr.right() - 5.0, tr.center().y);
            let kx = x0 + k * (x1 - x0);
            ui.painter().line_segment([pos2(x0, cy), pos2(x1, cy)], Stroke::new(2.0, t.track));
            ui.painter().line_segment([pos2(x0, cy), pos2(kx, cy)], Stroke::new(2.0, acc));
            ui.painter().circle_filled(pos2(kx, cy), if resp.hovered() || resp.dragged() { 6.0 } else { 5.0 }, t.icon);
            ui.painter().text(pos2(tr.left() - 8.0, sb.center().y), egui::Align2::RIGHT_CENTER, format!("{} px", v as i32), font.clone(), t.dim);
            msg_right = tr.left() - 60.0;
        }
        let now = ctx.input(|i| i.time);
        if self.message.as_ref().map(|m| m.1 == f64::MAX).unwrap_or(false) {
            self.message.as_mut().unwrap().1 = now + 3.0;
        }
        if let Some((m, until)) = &self.message {
            if now > *until {
                self.message = None;
            } else {
                ui.painter().text(pos2(msg_right, sb.center().y), egui::Align2::RIGHT_CENTER, m, font, acc);
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            }
        }

        if info_r.is_some() {
            self.info_ui(ctx, view_rect);
        }
        self.menu_ui(ctx);
        if self.options {
            self.options_ui(ctx);
        }
        self.confirm_ui(ctx);
        if open_dialog {
            if let Some(p) = platform::open_dialog(self.last_dir.as_deref()) {
                self.manage_mode = false;
                self.open(p);
            }
        }
        if to_view && self.current.is_some() {
            self.manage_mode = false;
            self.update_wanted();
        }
    }

    fn options_ui(&mut self, ctx: &egui::Context) {
        let t = self.theme();
        if let Some(w) = self.cache_win.as_mut() {
            if !w.ui(ctx, t, ACCENTS[self.st.accent].1) {
                self.cache_win = None;
                self.cache_used_val = None; // measure again
            }
            return;
        }
        let screen = ctx.content_rect();
        let size = vec2(680.0, 470.0).min(screen.size() - vec2(40.0, 40.0)).max(vec2(420.0, 240.0));
        let r = Rect::from_center_size(screen.center(), size);
        // one layer for the dimmed background and the window: the window's widgets come later, so they get the
        // clicks; a click on the dimmed background (outside the window) closes Options
        egui::Area::new(egui::Id::unique("options")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
            ui.set_min_size(screen.size());
            let bg = ui.allocate_rect(screen, Sense::click());
            ui.painter().rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(90));
            if bg.clicked() && !bg.interact_pointer_pos().map(|p| r.contains(p)).unwrap_or(false) {
                self.options = false;
            }
            // the window itself swallows clicks that hit no widget
            let _ = ui.allocate_rect(r, Sense::click());
            let p = ui.painter();
            p.rect_filled(r, CornerRadius::same(6), t.panel);
            let side = Rect::from_min_size(r.min, vec2(150.0, size.y));
            p.rect_filled(side, CornerRadius { nw: 6, sw: 6, ne: 0, se: 0 }, t.bar);
            let pages = ["General", "Input", "Appearance", "About"];
            for (i, name) in pages.iter().enumerate() {
                let br = Rect::from_min_size(side.min + vec2(8.0, 12.0 + i as f32 * 34.0), vec2(134.0, 30.0));
                let resp = ui.interact(br, egui::Id::unique(("page", i)), Sense::click());
                if resp.clicked() {
                    self.opt_page = i;
                }
                if self.opt_page == i {
                    ui.painter().rect_filled(br, CornerRadius::same(4), self.accent());
                } else if resp.hovered() {
                    ui.painter().rect_filled(br, CornerRadius::same(4), t.hover);
                }
                let col = if self.opt_page == i { Color32::WHITE } else { t.text };
                ui.painter().text(br.left_center() + vec2(12.0, 0.0), egui::Align2::LEFT_CENTER, *name, FontId::proportional(14.0), col);
            }
            let content = Rect::from_min_max(pos2(side.right() + 22.0, r.top() + 18.0), r.max - vec2(20.0, 16.0));
            let mut outer = ui.new_child(egui::UiBuilder::new().max_rect(content).layout(egui::Layout::top_down(egui::Align::Min)));
            outer.set_clip_rect(content);
            let before = (self.st.theme, self.st.accent, self.st.wheel, self.st.preload, self.st.color, self.st.cache_mb);
            let mut reset = false;
            // same scrolling as the Options of VibePlayer: egui's floating scroll bar
            egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt(("opt_scroll", self.opt_page)).show(&mut outer, |cu| {
            egui::Frame::NONE.inner_margin(egui::Margin::symmetric(6, 2)).show(cu, |cu| {
            match self.opt_page {
                0 => {
                    cu.label(egui::RichText::new("Browsing").size(15.0).color(t.text));
                    cu.checkbox(&mut self.st.preload, "Preload neighboring pictures");
                    cu.add_space(10.0);
                    cu.label(egui::RichText::new("Color").size(15.0).color(t.text));
                    cu.checkbox(&mut self.st.color, "Color management (convert embedded profiles to sRGB)");
                    cu.add_space(10.0);
                    cu.label(egui::RichText::new("Thumbnail cache").size(15.0).color(t.text));
                    const STEPS: [u64; 8] = [0, 256, 512, 1024, 2048, 5120, 10240, 20480];
                    let mut idx = STEPS.iter().position(|&v| v >= self.st.cache_mb).unwrap_or(3) as f64;
                    let fmt = |v: f64| -> String {
                        let mb = STEPS[(v.round() as usize).min(STEPS.len() - 1)];
                        if mb == 0 { "Off".into() } else if mb < 1024 { format!("{} MB", mb) } else { format!("{} GB", mb / 1024) }
                    };
                    cu.add(egui::Slider::new(&mut idx, 0.0..=(STEPS.len() - 1) as f64).step_by(1.0).custom_formatter(move |v, _| fmt(v)).custom_parser(|_| None));
                    let mb = STEPS[(idx.round() as usize).min(STEPS.len() - 1)];
                    if mb != self.st.cache_mb {
                        self.st.cache_mb = mb;
                        crate::thumbs::CACHE_MB.store(mb, std::sync::atomic::Ordering::Relaxed);
                    }
                    if self.cache_used_val.is_none() && self.cache_used.is_none() {
                        let (tx, rx) = std::sync::mpsc::channel();
                        let c = ctx.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(crate::thumbs::used());
                            c.request_repaint();
                        });
                        self.cache_used = Some(rx);
                    }
                    if let Some(v) = self.cache_used.as_ref().and_then(|rx| rx.try_recv().ok()) {
                        self.cache_used_val = Some(v);
                        self.cache_used = None;
                    }
                    cu.horizontal(|h| {
                        let used = match self.cache_used_val {
                            Some(b) => format!("Used: {}", size_text(b)),
                            None => "Used: …".into(),
                        };
                        h.label(egui::RichText::new(used).color(t.dim));
                        if h.button("  Manage cache…  ").clicked() {
                            self.cache_win = Some(crate::cachewin::CacheWin::new(ctx));
                        }
                    });
                }
                1 => {
                    cu.label(egui::RichText::new("Mouse wheel").size(15.0).color(t.text));
                    cu.radio_value(&mut self.st.wheel, Wheel::Browse, "Next / previous picture (Ctrl + wheel zooms)");
                    cu.radio_value(&mut self.st.wheel, Wheel::Zoom, "Zoom (Ctrl + wheel browses)");
                    cu.add_space(10.0);
                    cu.label(egui::RichText::new("Keys").size(15.0).color(t.text));
                    let keys = [
                        ("Right, Down, PgDn, Space", "Next picture"),
                        ("Left, Up, PgUp, Backspace", "Previous picture"),
                        ("Home / End", "First / last picture"),
                        ("+ / −", "Zoom in / out"),
                        ("1 / 0", "Actual size / fit to window"),
                        ("R / L", "Rotate right / left"),
                        ("F, F11, Enter, double-click", "Fullscreen"),
                        ("Delete · Shift+Delete", "Move to Recycle Bin · delete permanently"),
                        ("M", "Show mipmaps (DDS)"),
                        ("I", "Info panel"),
                        ("P · , / .", "Play / pause · previous / next frame"),
                        ("Ctrl+C · Ctrl+Shift+C", "Copy picture · copy path"),
                        ("Ctrl+E", "Open in File Manager"),
                        ("Tab", "Switch between View and Manage"),
                        ("Ctrl+O · F10 · Esc", "Open · Options · close"),
                    ];
                    let manage_keys = [
                        ("Click · Ctrl+click", "Select · add or remove"),
                        ("Shift+click · Ctrl+Shift+click", "Select a range · add a range"),
                        ("Drag on empty space", "Select with a rectangle (Ctrl: add)"),
                        ("Arrows, PgUp/PgDn, Home/End", "Move (Shift: select, Ctrl: cursor only)"),
                        ("Ctrl+Space", "Add or remove the item at the cursor"),
                        ("Ctrl+A · Ctrl+I · Esc", "Select all · invert · select none"),
                        ("Enter, double-click", "Open"),
                        ("Backspace · F5", "Up one folder · refresh"),
                        ("Ctrl + wheel, + / −", "Size of thumbnails"),
                    ];
                    egui::Grid::new("keys").spacing(vec2(16.0, 3.0)).show(cu, |g| {
                        for (k, d) in keys {
                            g.label(egui::RichText::new(k).color(t.dim).size(12.5));
                            g.label(egui::RichText::new(d).size(12.5));
                            g.end_row();
                        }
                    });
                    cu.add_space(10.0);
                    cu.label(egui::RichText::new("Manage").size(15.0).color(t.text));
                    egui::Grid::new("keys_manage").spacing(vec2(16.0, 3.0)).show(cu, |g| {
                        for (k, d) in manage_keys {
                            g.label(egui::RichText::new(k).color(t.dim).size(12.5));
                            g.label(egui::RichText::new(d).size(12.5));
                            g.end_row();
                        }
                    });
                }
                2 => {
                    cu.label(egui::RichText::new("Theme").size(15.0).color(t.text));
                    let st = &mut self.st;
                    cu.horizontal(|h| {
                        for (i, th) in THEMES.iter().enumerate() {
                            if swatch(h, th.bg, st.theme == i, th.name, t.text) {
                                st.theme = i;
                            }
                        }
                    });
                    cu.add_space(6.0);
                    cu.label(egui::RichText::new("Accent color").size(15.0).color(t.text));
                    cu.horizontal(|h| {
                        for (i, (name, col)) in ACCENTS.iter().enumerate() {
                            if swatch(h, *col, st.accent == i, name, t.text) {
                                st.accent = i;
                            }
                        }
                    });
                    cu.add_space(14.0);
                    if cu.button("  Reset to defaults  ").clicked() {
                        // the window place and the last folder are not settings people set: kept
                        *st = Settings { restored: st.restored, last_dir: st.last_dir.clone(), ..Settings::default() };
                        reset = true;
                    }
                }
                _ => {
                    cu.label(egui::RichText::new(format!("{} {}", APP_NAME, VERSION)).size(16.0).color(t.text));
                    cu.label("A fast picture viewer. Free software, no telemetry, no network access.");
                    cu.add_space(8.0);
                    cu.label(egui::RichText::new("License").size(15.0).color(t.text));
                    cu.label("GNU General Public License v3");
                    cu.add_space(8.0);
                    cu.label(egui::RichText::new("Built with").size(15.0).color(t.text));
                    cu.label(egui::RichText::new("egui / eframe (MIT or Apache-2.0)\nwindows-sys (MIT or Apache-2.0)\nUbuntu font (Ubuntu Font Licence)\nAll picture decoders and the color management are own code.\nVP8 tables from RFC 6386 / libwebp (BSD). BC7 tables from the BPTC specification.").size(12.5).color(t.dim));
                }
            }
            });
            });
            if reset {
                // what other parts keep their own copy of
                crate::thumbs::CACHE_MB.store(self.st.cache_mb, std::sync::atomic::Ordering::Relaxed);
                if let Some(m) = self.manage.as_mut() {
                    m.thumb = self.st.thumb;
                    m.tile = self.st.tile;
                    m.film = self.st.film;
                    m.dsize = self.st.dsize;
                    m.cols_w = self.st.cols;
                    m.sort = self.st.sort;
                    m.tree_w = self.st.tree_w;
                    m.view = crate::manage::ViewMode::Thumbnails;
                    m.sort_items();
                }
                self.st.save();
            }
            if before != (self.st.theme, self.st.accent, self.st.wheel, self.st.preload, self.st.color, self.st.cache_mb) {
                self.st.save();
                if before.4 != self.st.color {
                    // decode again with / without the colour conversion
                    crate::decode::COLOR_MANAGE.store(self.st.color, std::sync::atomic::Ordering::Relaxed);
                    self.entries.clear();
                    self.shown_path = None;
                    if let Some(m) = self.manage.as_mut() {
                        m.reload_thumbs();
                    }
                }
                self.update_wanted();
            }
        });
    }
}

impl ImgApp {
    /// "Delete permanently?" window: Delete / Cancel; Cancel has the keyboard focus at first.
    fn confirm_ui(&mut self, ctx: &egui::Context) {
        let Some((files, from_manage, focus_delete, no_bin)) = self.confirm.clone() else { return };
        // Tab and Enter belong to this window: no widget behind it may take the keyboard focus (Enter would click it)
        if let Some(f) = ctx.memory(|m| m.focused()) {
            ctx.memory_mut(|m| m.surrender_focus(f));
        }
        let t = self.theme();
        let acc = self.accent();
        let screen = ctx.content_rect();
        let r = Rect::from_center_size(screen.center(), vec2(460.0, 150.0));
        let mut answer: Option<bool> = None;
        let mut focus = focus_delete;
        ctx.input(|i| {
            if i.key_pressed(Key::Escape) {
                answer = Some(false);
            }
            if i.key_pressed(Key::Tab) || i.key_pressed(Key::ArrowLeft) || i.key_pressed(Key::ArrowRight) {
                focus = !focus;
            }
            if i.key_pressed(Key::Enter) {
                answer = Some(focus);
            }
        });
        egui::Area::new(egui::Id::unique("confirm")).order(egui::Order::Foreground).constrain(false).fixed_pos(screen.min).show(ctx, |ui| {
            ui.set_min_size(screen.size());
            let bg = ui.allocate_rect(screen, Sense::click());
            ui.painter().rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(90));
            if bg.clicked() && !bg.interact_pointer_pos().map(|p| r.contains(p)).unwrap_or(false) {
                answer = Some(false);
            }
            let _ = ui.allocate_rect(r, Sense::click());
            let p = ui.painter();
            p.rect_filled(r, CornerRadius::same(6), t.panel);
            p.text(pos2(r.left() + 22.0, r.top() + 30.0), egui::Align2::LEFT_CENTER, "Delete permanently?", FontId::proportional(16.0), t.text);
            let what = if files.len() == 1 {
                files[0].file_name().map(|n| format!("\u{201C}{}\u{201D}", n.to_string_lossy())).unwrap_or_default()
            } else {
                format!("{} files", files.len())
            };
            let job = egui::text::LayoutJob {
                wrap: egui::text::TextWrapping { max_width: r.width() - 44.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') },
                ..egui::text::LayoutJob::simple(format!("{} will be deleted.", what), FontId::proportional(13.0), t.text, f32::INFINITY)
            };
            let g = p.layout_job(job);
            p.galley(pos2(r.left() + 22.0, r.top() + 54.0), g, t.text);
            let why = if no_bin { "This drive has no Recycle Bin, so this cannot be undone." } else { "This cannot be undone." };
            p.text(pos2(r.left() + 22.0, r.top() + 84.0), egui::Align2::LEFT_CENTER, why, FontId::proportional(13.0), t.dim);
            // buttons: Delete, Cancel (right aligned)
            let bw = 96.0;
            let by = r.bottom() - 22.0 - 28.0;
            let cancel = Rect::from_min_size(pos2(r.right() - 22.0 - bw, by), vec2(bw, 28.0));
            let delete = Rect::from_min_size(pos2(cancel.left() - 10.0 - bw, by), vec2(bw, 28.0));
            for (rect, label, is_delete) in [(delete, "Delete", true), (cancel, "Cancel", false)] {
                let resp = ui.interact(rect, egui::Id::unique(("confirm_btn", is_delete)), Sense::click());
                let fill = if resp.hovered() { t.hover.gamma_multiply(1.3) } else { t.hover };
                ui.painter().rect_filled(rect, CornerRadius::same(4), fill);
                if focus == is_delete {
                    ui.painter().rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.5, acc), egui::StrokeKind::Inside);
                }
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, label, FontId::proportional(13.5), t.text);
                if resp.clicked() {
                    answer = Some(is_delete);
                }
            }
        });
        match answer {
            None => {
                if let Some(c) = self.confirm.as_mut() {
                    c.2 = focus;
                }
            }
            Some(yes) => {
                self.confirm = None;
                self.confirm_closed = ctx.cumulative_frame_nr();
                if yes {
                    if from_manage {
                        if let Some(m) = self.manage.as_mut() {
                            let act = m.remove_files(files, true);
                            self.pending_manage_act = Some(act);
                        }
                    } else if let Some(c) = files.into_iter().next() {
                        self.delete_file(c, true);
                    }
                }
                ctx.request_repaint();
            }
        }
    }
}

const MENU_W: f32 = 230.0;

#[derive(Clone, Copy, PartialEq)]
enum MenuKind {
    View,
    Manage,
    /// a folder in the Manage tree
    Tree,
    /// the Batch queue
    Queue,
    /// Duplicates (its rows come from it)
    Dups,
}
const MENU_RH: f32 = 26.0;

impl ImgApp {
    /// Right-click menu drawn like the menus of VibePlayer: flat, rows across the whole width, hints on the right.
    fn menu_ui(&mut self, ctx: &egui::Context) {
        let Some((pos, kind)) = self.menu else {
            self.menu_seen = None;
            return;
        };
        if kind == MenuKind::Dups && self.dups.as_ref().map(|d| d.menu.is_none()).unwrap_or(true) {
            // its picture is gone (deleted, or a new search began)
            self.menu = None;
            self.menu_seen = None;
            return;
        }
        if self.menu_seen != Some(pos) {
            // a new menu: Shift held now decides between Delete and Delete permanently (as in Explorer)
            self.menu_seen = Some(pos);
            self.menu_shift = ctx.input(|i| i.modifiers.shift);
        }
        let manage = kind != MenuKind::View;
        let t = self.theme();
        let mut items: Vec<Option<(&'static str, &'static str, &'static str)>> = Vec::new();
        if kind == MenuKind::Dups {
            if let Some(m) = self.dups.as_ref().and_then(|d| d.menu.as_ref()) {
                items = m.1.clone();
            }
        } else if kind == MenuKind::Queue {
            let has_sel = self.batch.as_ref().map(|b| !b.sel.is_empty()).unwrap_or(false);
            if has_sel {
                items.push(Some(("q_remove", "Remove from queue", "Del")));
            }
            items.push(Some(("q_clear", "Clear queue", "")));
        } else if kind == MenuKind::Tree {
            items.push(Some(("tree_show", "Open in File Manager", "")));
            items.push(None);
            items.push(Some(("tree_clear", "Clear thumbnails", "")));
        } else {
            if manage {
                items.push(Some(("open", "Open", "Enter")));
            }
            items.push(Some(("show", "Open in File Manager", "Ctrl+E")));
            items.push(None);
            items.push(Some(("copy", "Copy", "Ctrl+C")));
            items.push(Some(("path", "Copy path", "Ctrl+Shift+C")));
            items.push(None);
            // with Shift held: delete for good (asks first)
            // Shift held when the menu opened (as in Explorer), or pressed while it is open
            if self.menu_shift || ctx.input(|i| i.modifiers.shift) {
                items.push(Some(("delete_perm", "Delete permanently", "Shift+Del")));
            } else {
                items.push(Some(("delete", "Delete", "Del")));
            }
        }
        let h: f32 = items.iter().map(|i| if i.is_some() { MENU_RH } else { 13.0 }).sum::<f32>() + 8.0;
        let screen = ctx.content_rect();
        let x = pos.x.min(screen.right() - MENU_W - 2.0).max(screen.left());
        let y = if pos.y + h > screen.bottom() { (pos.y - h).max(screen.top()) } else { pos.y };
        let rect = Rect::from_min_size(pos2(x, y), vec2(MENU_W, h));
        let mut chosen: Option<&'static str> = None;
        let mut close = false;
        egui::Area::new(egui::Id::unique("ctxmenu")).order(egui::Order::Tooltip).constrain(false).fixed_pos(rect.min).show(ctx, |ui| {
            let _ = ui.allocate_rect(rect, Sense::click());
            let p = ui.painter();
            p.rect_filled(rect, CornerRadius::same(4), t.bar);
            let font = FontId::proportional(14.0);
            let small = FontId::proportional(12.0);
            let mut yy = rect.top() + 4.0;
            for it in &items {
                match it {
                    Some((cmd, label, hint)) => {
                        let r = Rect::from_min_size(pos2(rect.left(), yy), vec2(MENU_W, MENU_RH));
                        let resp = ui.interact(r, egui::Id::unique(("mi", *cmd)), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(r, CornerRadius::ZERO, t.hover);
                        }
                        ui.painter().text(pos2(r.left() + 14.0, r.center().y), egui::Align2::LEFT_CENTER, *label, font.clone(), t.text);
                        ui.painter().text(pos2(r.right() - 14.0, r.center().y), egui::Align2::RIGHT_CENTER, *hint, small.clone(), t.dim);
                        if resp.clicked() {
                            chosen = Some(cmd);
                        }
                        yy += MENU_RH;
                    }
                    None => {
                        let ppp = ui.ctx().pixels_per_point();
                        let ly = ((yy + 6.0) * ppp).floor() / ppp + 0.5 / ppp;
                        ui.painter().line_segment([pos2(rect.left() + 14.0, ly), pos2(rect.right() - 14.0, ly)], Stroke::new(1.0 / ppp, t.track));
                        yy += 13.0;
                    }
                }
            }
        });
        // a click elsewhere or Esc closes the menu
        ctx.input(|i| {
            if i.key_pressed(Key::Escape) {
                close = true;
            }
            if i.pointer.any_pressed() {
                if let Some(pp) = i.pointer.interact_pos() {
                    if !rect.contains(pp) {
                        close = true;
                    }
                }
            }
        });
        if let Some(c) = chosen {
            self.menu = None;
            if kind == MenuKind::Dups {
                if let Some(d) = self.dups.as_mut() {
                    d.menu = None;
                    let a = d.menu_command(c, ctx);
                    self.dups_act(a);
                }
            } else if kind == MenuKind::Queue {
                if let Some(b) = self.batch.as_mut() {
                    if c == "q_clear" { b.clear() } else { b.remove_selected() }
                }
            } else if manage {
                if let Some(m) = self.manage.as_mut() {
                    let act = m.menu_command(c, ctx);
                    self.pending_manage_act = Some(act);
                }
            } else {
                self.menu_cmd = Some(c);
            }
            ctx.request_repaint();
        } else if close {
            self.menu = None;
            if let Some(d) = self.dups.as_mut() {
                d.menu = None;
            }
        }
    }
}

fn swatch(ui: &mut egui::Ui, col: Color32, selected: bool, tip: &str, ring: Color32) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
    let p = ui.painter();
    if selected {
        p.circle_stroke(r.center(), 13.5, Stroke::new(2.0, ring));
    } else if resp.hovered() {
        p.circle_stroke(r.center(), 13.5, Stroke::new(1.0, ring.gamma_multiply(0.5)));
    }
    p.circle_filled(r.center(), 10.0, col);
    p.circle_stroke(r.center(), 10.0, Stroke::new(1.0, Color32::from_gray(128).gamma_multiply(0.6)));
    resp.on_hover_text(tip).clicked()
}

fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

pub fn size_text(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.2} GB", b as f64 / (1u64 << 30) as f64)
    } else if b >= 1 << 20 {
        format!("{:.1} MB", b as f64 / (1u64 << 20) as f64)
    } else {
        format!("{:.1} KB", b as f64 / 1024.0)
    }
}

/// `\\?\C:\x` → `C:\x` (canonicalize adds the prefix on Windows).
/// Absolute path as the user knows it: mapped drive letters and shortcut-free, without the `\\?\` form
/// (std::fs::canonicalize would turn Z:\x into \\?\UNC\server\share\x).
/// A shortcut (.lnk) stands for what it points to (the first of its paths that exists).
pub fn resolve_link(p: PathBuf) -> PathBuf {
    if p.extension().map(|x| x.eq_ignore_ascii_case("lnk")).unwrap_or(false) {
        if let Some(t) = crate::lnk::targets(&p).into_iter().find(|t| t.exists()) {
            return t;
        }
    }
    p
}

pub fn full_path(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Natural order as in Explorer: case-insensitive, digit runs compared by value.
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    // without allocations: big folders make many comparisons while sorting
    use std::cmp::Ordering::*;
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let si = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let sj = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let (na, nb) = (a[si..i].trim_start_matches('0'), b[sj..j].trim_start_matches('0'));
            let o = na.len().cmp(&nb.len()).then(na.cmp(nb));
            if o != Equal {
                return o;
            }
        } else {
            let (ca, cb) = (a[i..].chars().next().unwrap_or(' '), b[j..].chars().next().unwrap_or(' '));
            let (la, lb) = (ca.to_lowercase().next().unwrap_or(ca), cb.to_lowercase().next().unwrap_or(cb));
            if la != lb {
                return la.cmp(&lb);
            }
            i += ca.len_utf8();
            j += cb.len_utf8();
        }
    }
    a[i..].chars().count().cmp(&b[j..].chars().count())
}

#[cfg(test)]
mod natural_test {
    #[test]
    fn natural_order() {
        let mut v = vec!["img10.jpg", "IMG2.jpg", "img1.jpg", "Žluť 3", "žluť 03b", "a", "a0", "a00", "b", "Á1", "á01x"];
        v.sort_by(|a, b| super::natural_cmp(a, b));
        assert_eq!(&v[..5], &["a", "a0", "a00", "b", "img1.jpg"]);
        assert_eq!(v[5], "IMG2.jpg");
        assert_eq!(v[6], "img10.jpg");
    }
}

impl eframe::App for ImgApp {
    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] {
        self.theme().bg.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.st.save();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.frames += 1;
        if let Some(t) = self.save_at {
            let now = std::time::Instant::now();
            if now >= t {
                self.save_at = None;
                self.st.save();
            } else {
                ctx.request_repaint_after(t - now);
            }
        }
        if self.options {
            self.cache_mb_open.get_or_insert(self.st.cache_mb);
        } else {
            self.cache_used_val = None; // measured again the next time Options opens
            if let Some(was) = self.cache_mb_open.take() {
                if self.st.cache_mb < was {
                    std::thread::spawn(crate::thumbs::trim_cache);
                }
            }
        }
        // files and folders dropped on the window (View or Manage)
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if self.manage_mode && self.dups_mode && !dropped.is_empty() {
            // Duplicates: folders and pictures dropped are searched
            let paths: Vec<PathBuf> = dropped.into_iter().map(|p| full_path(&resolve_link(p))).collect();
            if let Some(d) = self.dups.as_mut() {
                d.add_sources(paths);
                d.tab = crate::dupsui::Tab::Scan;
            }
        } else if self.manage_mode && self.batch_mode && !dropped.is_empty() {
            // Batch: everything dropped goes into the queue
            let paths: Vec<PathBuf> = dropped.into_iter().map(|p| full_path(&resolve_link(p))).collect();
            if let Some(b) = self.batch.as_mut() {
                b.add(paths, None, &ctx);
            }
        } else if let Some(p) = dropped.into_iter().next().map(resolve_link) {
            if self.manage_mode && p.is_file() {
                // in Manage a picture opens its folder, with the picture selected
                let p = full_path(&p);
                let dir = p.parent().map(|d| d.to_path_buf());
                self.enter_manage(&ctx, dir, Some(p));
            } else {
                self.open(p);
            }
        }
        if let Some(d) = self.pending_dir.take() {
            self.enter_manage(&ctx, Some(d), None);
        }
        self.apply_style(&ctx);
        self.ensure_icons(&ctx);
        let dark = self.theme().dark;
        if self.dark_title != Some(dark) && self.frames > 1 {
            platform::set_dark_title(dark);
            self.dark_title = Some(dark);
        }
        // paths from later program starts (single instance)
        while let Ok((p, mon)) = self.open_rx.try_recv() {
            if let Some(m) = mon {
                let s = m.scale.max(0.5);
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos2(m.x as f32 / s + 40.0, m.y as f32 / s + 40.0)));
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
                self.fullscreen = false;
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            platform::bring_to_front();
            if !p.as_os_str().is_empty() {
                self.open_from_outside(p);
            }
        }
        self.receive(&ctx);
        if let Some(ok) = self.copy_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.copy_rx = None;
            self.flash(if ok { "Picture copied" } else { "Could not copy the picture" });
        }

        // remember the restored window rectangle
        ctx.input(|i| {
            let vp = i.viewport();
            if vp.maximized == Some(false) && vp.fullscreen != Some(true) && vp.minimized != Some(true) {
                if let (Some(o), Some(inn)) = (vp.outer_rect, vp.inner_rect) {
                    self.st.restored = Some([o.min.x, o.min.y, inn.width(), inn.height()]);
                }
            }
        });

        // window title
        // Manage shows the folder, View the picture
        let manage_dir = if self.manage_mode { self.manage.as_ref().and_then(|m| m.dir.clone()) } else { None };
        let title = match (&manage_dir, &self.current) {
            _ if self.manage_mode && self.dups_mode => format!("Duplicates - {}", APP_NAME),
            _ if self.manage_mode && self.batch_mode => format!("Batch - {}", APP_NAME),
            (Some(d), _) => format!("{} - {}", d.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| d.to_string_lossy().to_string()), APP_NAME),
            (None, Some(p)) if !self.manage_mode => format!("{} - {}", p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), APP_NAME),
            _ => format!("{} {}", APP_NAME, VERSION),
        };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        let full = ctx.content_rect();
        let (top, status) = if self.fullscreen { (0.0, 0.0) } else { (TOP_H, STATUS_H) };
        let view_rect = Rect::from_min_max(pos2(full.left(), full.top() + top), pos2(full.right(), full.bottom() - status));
        let ppp = ctx.pixels_per_point();

        // animation
        let now = ctx.input(|i| i.time);
        if let Some(sp) = self.shown_path.clone() {
            if let Some(Entry::Ready(s)) = self.entries.get_mut(&sp) {
                if let Some(a) = s.anim.as_mut().filter(|a| a.player.len() > 1) {
                    let n = a.player.len();
                    let delay = |a: &AnimState, f: usize| a.player.delays[f] as f64 / 1000.0;
                    if a.playing {
                        if a.next_at == 0.0 {
                            a.next_at = now + delay(a, a.frame);
                        }
                        // the next frame is made on the player's thread while this one is on screen
                        a.player.prepare((a.frame + 1) % n);
                        if now >= a.next_at && a.target.is_none() {
                            a.target = Some((a.frame + 1) % n);
                        }
                    }
                    if let Some(t) = a.target {
                        // not ready yet: the player repaints when it is
                        if let Some(tiles) = a.player.take(t) {
                            set_tiles(&mut s.levels[0], tiles);
                            a.frame = t;
                            a.target = None;
                            if a.playing {
                                // from when this frame was due, not from now: late repaints must not add up
                                let d = delay(a, t);
                                a.next_at += d;
                                if a.next_at < now {
                                    a.next_at = now + d; // far behind (a slow frame, the window was hidden): start again
                                }
                                a.player.prepare((t + 1) % n);
                            }
                        }
                    }
                    if a.playing && a.target.is_none() {
                        ctx.request_repaint_after(std::time::Duration::from_secs_f64((a.next_at - now).max(0.001)));
                    }
                }
            }
        }

        if self.manage_mode {
            self.manage_frame(ui, &ctx, full, view_rect);
            return;
        }

        // ---- input ----
        let mut nav: i64 = 0;
        let mut go_first = false;
        let mut go_last = false;
        let (mut zoom_dir, mut zoom_anchor) = (0i32, None);
        let hover = ctx.pointer_hover_pos();
        let info_r = if self.st.info && !self.fullscreen { Some(self.info_rect(view_rect)) } else { None };
        // the picture uses the part of the window the Info panel leaves free
        let pic_rect = match info_r {
            Some(r) => Rect::from_min_max(view_rect.min, pos2(r.left(), view_rect.bottom())),
            None => view_rect,
        };
        let over_view = hover.map(|h| pic_rect.contains(h) && !info_r.map(|r| r.contains(h)).unwrap_or(false)).unwrap_or(false) && !self.options;
        let (wheel_browse, events, mods) = ctx.input(|i| (self.st.wheel == Wheel::Browse, i.events.clone(), i.modifiers));
        // the confirmation window takes the keys and the wheel
        let events = if self.confirm.is_some() || self.confirm_closed == ctx.cumulative_frame_nr() { Vec::new() } else { events };
        let mut toggle_full = false;
        // clicks on the frame buttons in the top bar (drawn later in the frame) count with the keys
        let mut frame_step: i64 = std::mem::take(&mut self.step_click);
        let mut toggle_play = false;
        let mut open_dialog = false;
        let mut close = false;
        let mut go_manage = false;
        let mut go_batch = false;
        let mut go_dups = false;
        // Tab goes back to the mode the picture was opened from
        let mut go_back = false;
        for e in &events {
            match e {
                egui::Event::MouseWheel { unit, delta, modifiers, .. } if over_view => {
                    let steps = match unit {
                        egui::MouseWheelUnit::Point => {
                            self.wheel_acc += delta.y;
                            let s = (self.wheel_acc / 50.0).trunc();
                            self.wheel_acc -= s * 50.0;
                            s as i64
                        }
                        egui::MouseWheelUnit::Line => {
                            self.wheel_acc += delta.y;
                            let s = self.wheel_acc.trunc();
                            self.wheel_acc -= s;
                            s as i64
                        }
                        egui::MouseWheelUnit::Page => delta.y.signum() as i64,
                    };
                    if steps != 0 {
                        let browse = wheel_browse != (modifiers.ctrl || modifiers.command);
                        if browse {
                            nav -= steps;
                        } else {
                            zoom_dir += steps as i32;
                            zoom_anchor = hover;
                        }
                    }
                }
                // a held key repeats: fine for moving and zooming, not for deleting or for switches
                egui::Event::Key { key, pressed: true, repeat: true, .. } if !matches!(key, Key::ArrowRight | Key::ArrowDown | Key::ArrowLeft | Key::ArrowUp | Key::PageDown | Key::PageUp | Key::Space | Key::Backspace | Key::Plus | Key::Equals | Key::Minus | Key::Comma | Key::Period) => {}
                egui::Event::Key { key, pressed: true, modifiers, .. } if !self.options => match key {
                    Key::ArrowRight | Key::ArrowDown | Key::PageDown | Key::Space => nav += 1,
                    Key::ArrowLeft | Key::ArrowUp | Key::PageUp | Key::Backspace => nav -= 1,
                    Key::Home => go_first = true,
                    Key::End => go_last = true,
                    Key::Plus | Key::Equals => zoom_dir += 1,
                    Key::Minus => zoom_dir -= 1,
                    Key::Num1 => {
                        self.zoom_to(1.0, None, pic_rect, ppp);
                        self.view.off = Vec2::ZERO;
                    }
                    Key::Num0 => {
                        self.view.fit = true;
                        self.view.stretch = true;
                        self.view.off = Vec2::ZERO;
                    }
                    Key::R => self.view.rot = (self.view.rot + 1) % 4,
                    Key::L => self.view.rot = (self.view.rot + 3) % 4,
                    Key::F | Key::F11 | Key::Enter => toggle_full = true,
                    Key::Delete if modifiers.shift => {
                        if let Some(c) = self.current.clone().filter(|_| self.current_is_visible()) {
                            self.confirm = Some((vec![c], false, false, false));
                        }
                    }
                    Key::Delete => self.delete_current(),
                    Key::M => self.view.mips = !self.view.mips,
                    Key::I => {
                        self.st.info = !self.st.info;
                        self.st.save();
                    }
                    Key::P => toggle_play = true,
                    Key::Comma => frame_step -= 1,
                    Key::Period => frame_step += 1,
                    Key::O if modifiers.ctrl || modifiers.command => open_dialog = true,
                    Key::C if (modifiers.ctrl || modifiers.command) && modifiers.shift => self.copy_path(),
                    Key::C if modifiers.ctrl || modifiers.command => self.copy_image(),
                    Key::E if modifiers.ctrl || modifiers.command => {
                        if let Some(c) = &self.current {
                            platform::show_in_folder(c);
                        }
                    }
                    Key::Tab => go_back = true,
                    Key::B if modifiers.ctrl || modifiers.command => go_batch = true,
                    Key::D if modifiers.ctrl || modifiers.command => go_dups = true,
                    Key::F10 => self.options = true,
                    Key::Escape if self.menu.is_some() || egui::Popup::is_any_open(&ctx) => {}
                    Key::Escape => {
                        if self.fullscreen {
                            toggle_full = true;
                        } else {
                            close = true;
                        }
                    }
                    _ => {}
                },
                egui::Event::Key { key: Key::Escape | Key::F10, pressed: true, .. } if self.options && self.cache_win.is_none() => self.options = false,
                _ => {}
            }
        }
        let _ = mods;

        // ---- picture area ----
        let resp = ui.interact(pic_rect, egui::Id::unique("view"), Sense::click_and_drag());
        if resp.double_clicked() {
            toggle_full = true;
        }
        if resp.secondary_clicked() && self.current.is_some() {
            self.menu = resp.interact_pointer_pos().map(|p| (p, MenuKind::View));
        }
        let menu_act: Option<&'static str> = self.menu_cmd.take();
        match menu_act {
            Some("show") => {
                if let Some(c) = &self.current {
                    platform::show_in_folder(c);
                }
            }
            Some("copy") => self.copy_image(),
            Some("path") => self.copy_path(),
            Some("delete") => self.delete_current(),
            Some("delete_perm") => {
                if let Some(c) = self.current.clone().filter(|_| self.current_is_visible()) {
                    self.confirm = Some((vec![c], false, false, false));
                }
            }
            _ => {}
        }
        if resp.dragged() {
            self.view.off += resp.drag_delta() * ppp;
            if self.view.fit {
                // dragging a fitted picture does nothing
                self.view.off = Vec2::ZERO;
            }
        }
        if zoom_dir != 0 {
            self.zoom_step(zoom_dir.signum(), zoom_anchor, pic_rect, ppp);
        }
        // keep the picture inside the view
        if let Some((cw, ch)) = self.content_size() {
            let z = self.cur_zoom(pic_rect.size() * ppp);
            let (dw, dh) = if self.view.rot % 2 == 1 { (ch * z, cw * z) } else { (cw * z, ch * z) };
            let vs = pic_rect.size() * ppp;
            let mx = ((dw - vs.x) / 2.0).max(0.0);
            let my = ((dh - vs.y) / 2.0).max(0.0);
            self.view.off.x = self.view.off.x.clamp(-mx, mx);
            self.view.off.y = self.view.off.y.clamp(-my, my);
        }
        if nav != 0 {
            self.step(nav);
        }
        if go_first {
            self.go_to(0);
        }
        if go_last && !self.folder.is_empty() {
            self.go_to(self.folder.len() - 1);
        }
        if let Some(sp) = self.shown_path.clone() {
            if let Some(Entry::Ready(s)) = self.entries.get_mut(&sp) {
                if let Some(a) = &mut s.anim {
                    if toggle_play {
                        a.playing = !a.playing;
                        a.next_at = 0.0;
                    }
                    if frame_step != 0 && a.player.len() > 1 {
                        a.playing = false;
                        // fast stepping goes on from the frame asked for last, not from the one on screen
                        let n = a.player.len() as i64;
                        let t = ((a.target.unwrap_or(a.frame) as i64 + frame_step).rem_euclid(n)) as usize;
                        a.target = if t == a.frame { None } else { Some(t) };
                        a.player.prepare(t);
                        ctx.request_repaint();
                    }
                }
            }
        }
        self.draw_picture(ui, pic_rect);
        if let Some(Entry::Failed(e)) = self.current.as_ref().and_then(|c| self.entries.get(c)) {
            ui.painter().text(pic_rect.center(), egui::Align2::CENTER_CENTER, e, FontId::proportional(15.0), self.theme().dim);
        }

        // ---- top bar ----
        if !self.fullscreen {
            let t = self.theme();
            let bar = Rect::from_min_size(full.min, vec2(full.width(), TOP_H));
            ui.painter().rect_filled(bar, CornerRadius::ZERO, t.bar);
            let (has_mips, has_anim, playing, has_pic) = match self.shown() {
                Some(s) => (s.levels.len() > 1, s.anim.is_some(), s.anim.as_ref().map(|a| a.playing).unwrap_or(false), true),
                None => (false, false, false, false),
            };
            let y = bar.top();
            let mut x = bar.left() + 4.0;
            if self.icon_button(ui, &mut x, y, Icon::Menu, self.options, "Options (F10)", true) {
                self.options = !self.options;
            }
            if self.icon_button(ui, &mut x, y, Icon::Open, false, "Open (Ctrl+O)", true) {
                open_dialog = true;
            }
            if self.icon_button(ui, &mut x, y, Icon::Delete, false, "Move to Recycle Bin (Delete)", self.current.is_some() && cfg!(windows)) {
                self.delete_current();
            }
            self.separator(ui, &mut x, y);
            let idx = self.index();
            let n = self.folder.len();
            if self.icon_button(ui, &mut x, y, Icon::Prev, false, "Previous picture", idx.map(|i| i > 0).unwrap_or(false)) {
                self.step(-1);
            }
            if self.icon_button(ui, &mut x, y, Icon::Next, false, "Next picture", idx.map(|i| i + 1 < n).unwrap_or(false)) {
                self.step(1);
            }
            self.separator(ui, &mut x, y);
            if self.icon_button(ui, &mut x, y, Icon::RotLeft, false, "Rotate left (L)", has_pic) {
                self.view.rot = (self.view.rot + 3) % 4;
            }
            if self.icon_button(ui, &mut x, y, Icon::RotRight, false, "Rotate right (R)", has_pic) {
                self.view.rot = (self.view.rot + 1) % 4;
            }
            self.separator(ui, &mut x, y);
            if self.icon_button(ui, &mut x, y, Icon::ZoomOut, false, "Zoom out (−)", has_pic) {
                self.zoom_step(-1, None, pic_rect, ppp);
            }
            if self.icon_button(ui, &mut x, y, Icon::ZoomIn, false, "Zoom in (+)", has_pic) {
                self.zoom_step(1, None, pic_rect, ppp);
            }
            let stretched = self.view.fit && self.view.stretch;
            let actual = !stretched && (self.cur_zoom(pic_rect.size() * ppp) - 1.0).abs() < 1e-4;
            if self.icon_button(ui, &mut x, y, Icon::Actual, actual, "Actual size (1)", has_pic) {
                self.zoom_to(1.0, None, pic_rect, ppp);
                self.view.off = Vec2::ZERO;
            }
            if self.icon_button(ui, &mut x, y, Icon::Fit, stretched, "Fit to window (0)", has_pic) {
                self.view.fit = true;
                self.view.stretch = true;
                self.view.off = Vec2::ZERO;
            }
            if self.icon_button(ui, &mut x, y, Icon::Fullscreen, false, "Fullscreen (F)", true) {
                toggle_full = true;
            }
            if has_mips && self.icon_button(ui, &mut x, y, Icon::Mips, self.view.mips, "Show mipmaps (M)", true) {
                self.view.mips = !self.view.mips;
            }
            if has_anim {
                self.separator(ui, &mut x, y);
                if self.icon_button(ui, &mut x, y, Icon::StepBack, false, "Previous frame (,)", true) {
                    self.step_click -= 1;
                    ctx.request_repaint();
                }
                let (ic, tip) = if playing { (Icon::Pause, "Pause (P)") } else { (Icon::Play, "Play (P)") };
                let play = self.icon_button(ui, &mut x, y, ic, false, tip, true);
                if self.icon_button(ui, &mut x, y, Icon::StepFwd, false, "Next frame (.)", true) {
                    self.step_click += 1;
                    ctx.request_repaint();
                }
                if play {
                    if let Some(sp) = self.shown_path.clone() {
                        if let Some(Entry::Ready(s)) = self.entries.get_mut(&sp) {
                            if let Some(a) = &mut s.anim {
                                a.playing = !a.playing;
                                a.next_at = 0.0;
                            }
                        }
                    }
                }
            }
        }

        if !self.fullscreen {
            let mut x = full.right() - 4.0 - 32.0;
            if self.icon_button(ui, &mut x, full.top(), Icon::Info, self.st.info, "Info (I)", true) {
                self.st.info = !self.st.info;
                self.st.save();
            }
            match self.mode_tabs(ui, full.right() - 4.0 - 32.0 - 6.0, full.top()) {
                Some(1) => go_manage = true,
                Some(2) => go_batch = true,
                Some(3) => go_dups = true,
                _ => {}
            }
        }

        // ---- status bar ----
        if !self.fullscreen {
            let t = self.theme();
            let bar = Rect::from_min_max(pos2(full.left(), full.bottom() - STATUS_H), full.max);
            ui.painter().rect_filled(bar, CornerRadius::ZERO, t.bar);
            let mut x = bar.left() + 8.0;
            let font = FontId::proportional(12.5);
            let parts = self.status_text(ui, pic_rect);
            for (i, s) in parts.iter().enumerate() {
                if i > 0 {
                    let xx = (x * ppp).round() / ppp + 0.5 / ppp;
                    ui.painter().line_segment([pos2(xx, bar.top() + 5.0), pos2(xx, bar.bottom() - 5.0)], Stroke::new(1.0 / ppp, t.line));
                    x += 9.0;
                }
                let g = ui.painter().layout_no_wrap(s.clone(), font.clone(), t.text);
                let w = g.size().x;
                ui.painter().galley(pos2(x, bar.center().y - g.size().y / 2.0), g, t.text);
                x += w + 9.0;
            }
            if let Some((m, _)) = &self.message {
                ui.painter().text(pos2(bar.right() - 10.0, bar.center().y), egui::Align2::RIGHT_CENTER, m, font, self.accent());
            }
        }

        if info_r.is_some() {
            self.info_ui(&ctx, view_rect);
        }
        self.menu_ui(&ctx);
        if self.options {
            self.options_ui(&ctx);
        }
        self.confirm_ui(&ctx);

        if open_dialog {
            if let Some(p) = platform::open_dialog(self.last_dir.as_deref()) {
                self.open(p);
            }
        }
        if go_manage || go_batch || go_dups || go_back {
            let (b, d) = if go_back { (self.batch_mode, self.dups_mode) } else { (go_batch, go_dups) };
            self.enter_manage(&ctx, None, None);
            self.batch_mode = b;
            self.dups_mode = d;
            self.update_wanted();
            return;
        }
        if toggle_full {
            self.fullscreen = !self.fullscreen;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
        }
        if close {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.message.as_ref().map(|m| m.1 == f64::MAX).unwrap_or(false) {
            self.message.as_mut().unwrap().1 = now + 3.0;
        }
        if let Some((_, until)) = &self.message {
            if now > *until {
                self.message = None;
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            }
        }
        // a picture is on its way
        if let Some(c) = &self.current {
            if !self.entries.contains_key(c) && self.loader.busy_with(c) {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
    }
}

fn set_tiles(level: &mut Level, ts: Vec<loader::Tile>) {
    for (t, (_, h)) in ts.into_iter().zip(level.tiles.iter_mut()) {
        h.set(t.img, tex_opts(true));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_opened_in_the_explorer_is_shown() {
        let d = std::env::temp_dir().join(format!("vv_open_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let pic = d.join("a.bmp");
        std::fs::write(&pic, crate::decode::encode::bmp(&crate::decode::Image::new(8, 8))).unwrap();
        // Manage, Batch, Duplicates
        for (batch, dups) in [(false, false), (true, false), (false, true)] {
            let ctx = egui::Context::default();
            let repaint = std::sync::Arc::new(std::sync::Mutex::new(Some(ctx.clone())));
            let (tx, rx) = std::sync::mpsc::channel();
            let cc = eframe::CreationContext::_new_kittest(ctx.clone());
            let mut a = ImgApp::new(&cc, Settings::default(), Loader::new(1, repaint.clone()), None, rx, repaint);
            a.enter_manage(&ctx, Some(d.clone()), None);
            a.batch_mode = batch;
            a.dups_mode = dups;
            let frame = |a: &mut ImgApp| {
                let inp = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1600.0, 900.0))), ..Default::default() };
                let mut f = eframe::Frame::_new_kittest();
                let _ = ctx.run_ui(inp, |ui| eframe::App::ui(a, ui, &mut f));
            };
            frame(&mut a);
            // started without a file: only the window comes to the front
            tx.send((PathBuf::new(), None)).unwrap();
            frame(&mut a);
            assert!(a.manage_mode);
            tx.send((pic.clone(), None)).unwrap();
            frame(&mut a);
            assert!(!a.manage_mode);
            assert_eq!(a.current.as_ref(), Some(&pic));
            // a folder opens in Manage
            tx.send((d.clone(), None)).unwrap();
            frame(&mut a);
            frame(&mut a);
            assert!(a.manage_mode && !a.batch_mode && !a.dups_mode);
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
