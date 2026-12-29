// Manage mode: folder tree on the left, thumbnail grid in the middle.
use crate::app::natural_cmp;
use crate::config::Theme;
use crate::decode::is_supported_ext;
use crate::platform;
use crate::thumbs::Thumbs;
use eframe::egui::{self, pos2, vec2, Color32, CornerRadius, FontId, Key, Rect, Sense, Stroke, TextureHandle, TextureOptions, Vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

const ROW_H: f32 = 22.0;

#[derive(Clone)]
pub struct Item {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    /// a shortcut (.lnk) to the folder `path`; `name` is the shortcut's name
    pub link: bool,
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
}

impl Item {
    /// "JPG", "PNG", … or "Folder".
    pub fn kind(&self) -> String {
        if self.is_dir {
            "Folder".into()
        } else {
            self.path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default()
        }
    }
}

/// Columns of the Details view (also the sort keys).
pub const COLUMNS: [&str; 5] = ["Name", "Size", "Type", "Dimensions", "Modified"];
pub const COLUMN_W: [f32; 5] = [320.0, 90.0, 90.0, 110.0, 140.0];

/// How the folder is shown.
#[derive(Clone, Copy, PartialEq)]
pub enum ViewMode {
    Thumbnails,
    Details,
    Tiles,
    Filmstrip,
}

pub enum Act {
    None,
    /// Open a picture in View (with the pictures of the folder, in order).
    Open(PathBuf),
    /// Open from the menu: always View, also in Batch (where a double-click adds to the queue).
    View(PathBuf),
    /// The focused picture changed (for the Info panel / preloading).
    Focus(Option<PathBuf>),
    /// Files were deleted.
    Deleted(Vec<PathBuf>),
    /// Right click: show the menu here.
    Menu(egui::Pos2),
    /// Right click on a folder in the tree: show the folder menu here.
    TreeMenu(egui::Pos2),
    /// Shift+Delete: ask before deleting these files permanently.
    AskDelete(Vec<PathBuf>, bool),
    /// Files or folders dragged inside the program were let go on this folder (move or copy).
    Drop(Vec<PathBuf>, PathBuf),
}

/// Files or folders being dragged inside the program (to a folder, or to the Batch queue).
#[derive(Clone)]
pub struct DragFiles(pub Vec<PathBuf>);

pub struct Manage {
    pub dir: Option<PathBuf>,
    pub items: Vec<Item>,
    sel: HashSet<usize>,
    pub focus: Option<usize>,
    anchor: Option<usize>,
    pub thumb: f32,
    /// picture size in Tiles, thumbnail size in Filmstrip, icon size in Details
    pub tile: f32,
    pub film: f32,
    pub dsize: f32,
    pub view: ViewMode,
    /// Batch shows the folder always as Details (the Manage view setting stays as it is)
    pub force_details: bool,
    /// the folder under the pointer while files are dragged over it (the app shows "Move to …")
    pub drop_hover: Option<PathBuf>,
    last_view: Option<ViewMode>,
    pub cols_w: [f32; 5],
    /// sort column (index into COLUMNS) and descending
    pub sort: (usize, bool),
    /// sizes, columns or the sort order changed (to be saved)
    pub settings_changed: bool,
    dims: HashMap<PathBuf, (u32, u32)>,
    dims_rx: Option<Receiver<Option<Vec<(PathBuf, Option<(u32, u32)>)>>>>,
    dims_dir: Option<PathBuf>,
    dims_stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Filmstrip: where the focused picture is drawn (by the app)
    pub preview: Option<Rect>,
    pub tree_w: f32,
    /// true right after the tree edge was let go (the width should be saved)
    pub tree_w_done: bool,
    list_rx: Option<Receiver<(PathBuf, Vec<Item>)>>,
    tex: HashMap<PathBuf, TextureHandle>,
    no_thumb: HashSet<PathBuf>,
    thumbs: Thumbs,
    expanded: HashSet<PathBuf>,
    children: HashMap<PathBuf, Vec<(String, PathBuf, bool)>>,
    /// subfolders being listed on worker threads (a slow network folder must not stop the window)
    children_pending: HashSet<PathBuf>,
    children_tx: std::sync::mpsc::Sender<(PathBuf, Vec<(String, PathBuf, bool)>)>,
    children_rx: Receiver<(PathBuf, Vec<(String, PathBuf, bool)>)>,
    /// items drawn in the last frame (first, last): textures far from them are released
    visible: (usize, usize),
    repaint: egui::Context,
    /// Folders entered through a shortcut: (target, folder the shortcut is in). Up from the target goes back there.
    link_back: Vec<(PathBuf, PathBuf)>,
    /// the folder on screen is watched by the system; `changed` is set when something in it changes
    watch: Option<platform::Watch>,
    changed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// a new listing of the same folder (after a change), applied without losing the selection
    soft_rx: Option<Receiver<(PathBuf, Vec<Item>)>>,
    soft_at: f64,
    /// files being deleted on a worker thread: (gone, failed)
    del_rx: Option<Receiver<(Vec<PathBuf>, usize)>>,
    places: Vec<(String, PathBuf)>,
    scroll_to_focus: bool,
    pending_focus: Option<PathBuf>,
    pub message: Option<String>,
    /// Folder the tree menu was opened on.
    tree_menu: Option<PathBuf>,
    tree_menu_at: Option<egui::Pos2>,
    clear_rx: Option<Receiver<usize>>,
    /// Wheel scrolling of the grid: (from, to, start time); one notch = one row of thumbnails.
    wheel_anim: Option<(f32, f32, f64)>,
    /// Selecting with a dragged rectangle: start and current point (content coordinates), selection before it
    band: Option<(egui::Pos2, egui::Pos2, HashSet<usize>)>,
    /// files dragged over / let go on a folder of the tree (picked up by `ui`)
    tree_drop_hover: Option<PathBuf>,
    tree_drop: Option<(Vec<PathBuf>, PathBuf)>,
    /// Duplicates: the tree alone picks folders (a click marks one, a double-click hands it over)
    pick_mode: bool,
    picked: Option<PathBuf>,
    tree_add: Option<PathBuf>,
}

/// Subfolders for the tree: (label, folder, is a shortcut); shortcuts (.lnk) to folders are included.
fn subdirs(p: &Path) -> Vec<(String, PathBuf, bool)> {
    let mut v: Vec<(String, PathBuf, bool)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.filter_map(|e| e.ok()) {
            let path = e.path();
            let name = name_of(&path);
            if name.starts_with('.') || name.starts_with('$') {
                continue;
            }
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                v.push((name, path, false));
            } else if path.extension().map(|x| x.eq_ignore_ascii_case("lnk")).unwrap_or(false) {
                if let Some(t) = crate::lnk::folder(&path) {
                    v.push((path.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or(name), t, true));
                }
            }
        }
    }
    v.sort_by(|a, b| natural_cmp(&a.0, &b.0));
    v
}

/// Lists a folder on a worker thread: subfolders and shortcuts to folders, then the pictures.
fn list_folder(dir: PathBuf, ctx: &egui::Context) -> Receiver<(PathBuf, Vec<Item>)> {
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let mut dirs: Vec<Item> = Vec::new();
        let mut files: Vec<Item> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.filter_map(|e| e.ok()) {
                let p = e.path();
                let name = name_of(&p);
                if name.starts_with('$') {
                    continue;
                }
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    let modified = e.metadata().ok().and_then(|m| m.modified().ok());
                    dirs.push(Item { path: p, name, is_dir: true, link: false, size: 0, modified });
                } else if p.extension().map(|x| x.eq_ignore_ascii_case("lnk")).unwrap_or(false) {
                    // a shortcut to a folder is shown as that folder
                    if let Some(target) = crate::lnk::folder(&p) {
                        let modified = e.metadata().ok().and_then(|m| m.modified().ok());
                        let name = p.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or(name);
                        dirs.push(Item { path: target, name, is_dir: true, link: true, size: 0, modified });
                    }
                } else if p.extension().map(|x| is_supported_ext(&x.to_string_lossy().to_lowercase())).unwrap_or(false) {
                    let m = e.metadata().ok();
                    files.push(Item { path: p, name, is_dir: false, link: false, size: m.as_ref().map(|m| m.len()).unwrap_or(0), modified: m.and_then(|m| m.modified().ok()) });
                }
            }
        }
        dirs.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        files.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        dirs.extend(files);
        let _ = tx.send((dir, dirs));
        ctx.request_repaint();
    });
    rx
}

fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.to_string_lossy().to_string())
}

impl Manage {
    pub fn new(thumbs: Thumbs, ctx: &egui::Context) -> Manage {
        let (ctx_tx, ctx_rx) = std::sync::mpsc::channel();
        Manage {
            repaint: ctx.clone(),
            link_back: Vec::new(),
            watch: None,
            changed: Default::default(),
            soft_rx: None,
            soft_at: 0.0,
            del_rx: None,
            dir: None,
            items: Vec::new(),
            sel: HashSet::new(),
            focus: None,
            anchor: None,
            thumb: 160.0,
            tile: 96.0,
            film: 112.0,
            dsize: 24.0,
            view: ViewMode::Thumbnails,
            force_details: false,
            drop_hover: None,
            last_view: None,
            cols_w: COLUMN_W,
            sort: (0, false),
            settings_changed: false,
            dims: HashMap::new(),
            dims_rx: None,
            dims_dir: None,
            dims_stop: Default::default(),
            preview: None,
            tree_w: 240.0,
            tree_w_done: false,
            pick_mode: false,
            picked: None,
            tree_add: None,
            list_rx: None,
            tex: HashMap::new(),
            no_thumb: HashSet::new(),
            thumbs,
            expanded: HashSet::new(),
            children: HashMap::new(),
            children_pending: HashSet::new(),
            children_tx: ctx_tx,
            children_rx: ctx_rx,
            visible: (0, 0),
            places: platform::places(),
            scroll_to_focus: false,
            pending_focus: None,
            message: None,
            tree_menu: None,
            tree_menu_at: None,
            clear_rx: None,
            wheel_anim: None,
            band: None,
            tree_drop_hover: None,
            tree_drop: None,
        }
    }

    /// Opens a folder; `focus` selects a file in it once it is listed.
    pub fn open_dir(&mut self, dir: PathBuf, focus: Option<PathBuf>, ctx: &egui::Context) {
        if self.dir.as_ref() == Some(&dir) && self.list_rx.is_none() {
            if let Some(f) = focus {
                self.select_path(&f);
            }
            return;
        }
        // leaving a folder entered through a shortcut forgets the way back
        self.link_back.retain(|(t, _)| dir.starts_with(t));
        // what was learned about other folders is not kept (it would grow for the whole run)
        self.no_thumb.retain(|p| p.parent() == Some(dir.as_path()));
        self.dims.retain(|p, _| p.parent() == Some(dir.as_path()));
        self.dir = Some(dir.clone());
        self.dims_stop.store(true, std::sync::atomic::Ordering::Relaxed);
        self.dims_rx = None;
        self.dims_dir = None;
        self.items.clear();
        self.sel.clear();
        self.focus = None;
        self.anchor = None;
        // the tree shows where we are
        let mut a = dir.parent();
        while let Some(p) = a {
            self.expanded.insert(p.to_path_buf());
            a = p.parent();
        }
        self.list_rx = Some(list_folder(dir.clone(), ctx));
        // changes made outside (Recycle Bin restore, copying, other programs) show up by themselves; the
        // system tells us, nothing is polled
        let flag = self.changed.clone();
        let c = ctx.clone();
        self.watch = platform::watch_dir(&dir, move || {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
            c.request_repaint();
        });
        self.pending_focus = focus;
    }

    /// Thumbnails are made again (the colour management setting changed).
    pub fn reload_thumbs(&mut self) {
        self.tex.clear();
        self.no_thumb.clear();
    }

    fn select_path(&mut self, p: &Path) {
        if let Some(i) = self.items.iter().position(|it| it.path == p) {
            self.sel = HashSet::from([i]);
            self.focus = Some(i);
            self.anchor = Some(i);
            self.scroll_to_focus = true;
        }
    }

    /// Pictures of the current folder in display order.
    pub fn pictures(&self) -> Vec<PathBuf> {
        self.items.iter().filter(|i| !i.is_dir).map(|i| i.path.clone()).collect()
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        let mut v: Vec<usize> = self.sel.iter().copied().collect();
        v.sort();
        v.into_iter().filter_map(|i| self.items.get(i)).map(|i| i.path.clone()).collect()
    }

    /// A new listing of the folder on screen: the selection, the cursor and the scroll position stay; thumbnails
    /// of files that changed are made again.
    fn apply_listing(&mut self, items: Vec<Item>) -> Act {
        let old: HashMap<PathBuf, (u64, Option<std::time::SystemTime>)> = self.items.iter().map(|i| (i.path.clone(), (i.size, i.modified))).collect();
        let had_focus = self.focus.is_some();
        for it in &items {
            if let Some(o) = old.get(&it.path) {
                if *o != (it.size, it.modified) {
                    self.tex.remove(&it.path);
                    self.no_thumb.remove(&it.path);
                    self.dims.remove(&it.path);
                }
            }
        }
        // sort_items keeps the selection on the same files; the old list is still there for it
        let sel: HashSet<PathBuf> = self.sel.iter().filter_map(|&i| self.items.get(i)).map(|i| i.path.clone()).collect();
        let focus = self.focus.and_then(|f| self.items.get(f)).map(|i| i.path.clone());
        let anchor = self.anchor.and_then(|f| self.items.get(f)).map(|i| i.path.clone());
        self.items = items;
        self.sort_items();
        let pos = |p: &Option<PathBuf>, items: &[Item]| p.as_ref().and_then(|p| items.iter().position(|i| &i.path == p));
        self.focus = pos(&focus, &self.items);
        self.anchor = pos(&anchor, &self.items);
        self.sel = self.items.iter().enumerate().filter(|(_, i)| sel.contains(&i.path)).map(|(n, _)| n).collect();
        // sizes of new files; the scroll position stays
        self.dims_dir = None;
        self.scroll_to_focus = false;
        if let Some(d) = self.dir.clone() {
            self.children.remove(&d);
        }
        if had_focus && self.focus.is_none() {
            return Act::Focus(None);
        }
        Act::None
    }

    /// Opens a folder item; a shortcut remembers where it was, so Up comes back to it.
    fn open_item_dir(&mut self, it: &Item, ctx: &egui::Context) {
        if it.link {
            if let Some(d) = self.dir.clone() {
                self.link_back.push((it.path.clone(), d));
            }
        }
        self.open_dir(it.path.clone(), None, ctx);
    }

    pub fn can_go_up(&self) -> bool {
        self.dir.as_ref().map(|d| d.parent().is_some() || self.link_back.last().map(|l| &l.0 == d).unwrap_or(false)).unwrap_or(false)
    }

    /// Up one folder: back to the shortcut when the folder was entered through one.
    pub fn go_up(&mut self, ctx: &egui::Context) {
        let Some(d) = self.dir.clone() else { return };
        if self.link_back.last().map(|l| l.0 == d).unwrap_or(false) {
            let (target, origin) = self.link_back.pop().unwrap();
            self.open_dir(origin, Some(target), ctx);
        } else if let Some(p) = d.parent() {
            self.open_dir(p.to_path_buf(), Some(d.clone()), ctx);
        }
    }

    /// Selected files (not folders or shortcuts), for deleting.
    fn selected_files(&self) -> Vec<PathBuf> {
        self.selected_paths().into_iter().filter(|p| p.is_file()).collect()
    }

    fn delete(&mut self) -> Act {
        let paths = self.selected_files();
        if paths.is_empty() {
            return Act::None;
        }
        // on a drive without a Recycle Bin, Delete would delete for good: ask first
        if paths.iter().any(|p| !platform::has_recycle_bin(p)) {
            return Act::AskDelete(paths, true);
        }
        self.remove_files(paths, false)
    }

    /// Moves files to the Recycle Bin (one shell call for all), or deletes them for good, on a worker thread;
    /// the list is updated when it is done.
    pub fn remove_files(&mut self, paths: Vec<PathBuf>, permanent: bool) -> Act {
        if paths.is_empty() || self.del_rx.is_some() {
            return Act::None;
        }
        if paths.len() > 20 {
            self.message = Some(format!("Deleting {} files…", paths.len()));
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let c = self.repaint.clone();
        std::thread::spawn(move || {
            let gone: Vec<PathBuf> = if permanent { paths.iter().filter(|p| std::fs::remove_file(p).is_ok()).cloned().collect() } else { platform::move_to_trash_many(&paths) };
            let failed = paths.len() - gone.len();
            let _ = tx.send((gone, failed));
            c.request_repaint();
        });
        self.del_rx = Some(rx);
        Act::None
    }

    /// Files are gone: out of the list, the selection moves to what follows them.
    fn apply_deleted(&mut self, gone: Vec<PathBuf>, failed: usize) -> Act {
        if failed > 0 {
            self.message = Some(format!("Could not delete {} file{}", failed, if failed == 1 { "" } else { "s" }));
        }
        if gone.is_empty() {
            return Act::None;
        }
        let gone_set: HashSet<&PathBuf> = gone.iter().collect();
        let first = self.items.iter().position(|i| gone_set.contains(&i.path)).unwrap_or(0);
        self.items.retain(|i| !gone_set.contains(&i.path));
        self.sel.clear();
        if !self.items.is_empty() {
            let j = first.min(self.items.len() - 1);
            self.sel.insert(j);
            self.focus = Some(j);
            self.anchor = Some(j);
        } else {
            self.focus = None;
        }
        Act::Deleted(gone)
    }

    fn copy(&mut self) {
        let p = self.selected_paths();
        if !p.is_empty() && platform::copy_files(&p) {
            self.message = Some(format!("{} item{} copied", p.len(), if p.len() == 1 { "" } else { "s" }));
        }
    }

    fn copy_path(&mut self) {
        let p = self.selected_paths();
        if !p.is_empty() && platform::copy_text(&p.iter().map(|x| x.to_string_lossy().to_string()).collect::<Vec<_>>().join("\r\n")) {
            self.message = Some("Path copied".into());
        }
    }

    pub fn status(&self) -> String {
        if self.list_rx.is_some() {
            return "Loading…".into();
        }
        let pics = self.items.iter().filter(|i| !i.is_dir).count();
        let dirs = self.items.len() - pics;
        let mut s = format!("{} pictures", pics);
        if dirs > 0 {
            s += &format!(", {} folders", dirs);
        }
        if self.sel.len() > 1 {
            s += &format!(" · {} selected", self.sel.len());
        }
        s
    }

    fn tree_ui(&mut self, ui: &mut egui::Ui, rect: Rect, t: &Theme, accent: Color32, ctx: &egui::Context) {
        ui.painter().rect_filled(rect, CornerRadius::ZERO, t.bar);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(0.0, 6.0))).layout(egui::Layout::top_down(egui::Align::Min)));
        child.set_clip_rect(rect);
        let mut open: Option<PathBuf> = None;
        let mut toggle: Option<PathBuf> = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("tree").show(&mut child, |ui| {
            // rows follow each other without the window's item spacing (ROW_H is the whole row)
            ui.spacing_mut().item_spacing.y = 0.0;
            let places = self.places.clone();
            let mut rows: Vec<(usize, String, PathBuf, bool)> = Vec::new();
            for (label, p) in places {
                self.rows(&mut rows, 0, label, p, false);
            }
            for (depth, label, p, link) in rows {
                let (r, resp) = ui.allocate_exact_size(vec2(rect.width(), ROW_H), Sense::click_and_drag());
                // a folder in the tree can be dragged (to the Batch queue, or into another folder)
                if resp.drag_started() && !link {
                    egui::DragAndDrop::set_payload(ui.ctx(), DragFiles(vec![p.clone()]));
                }
                if !link && !self.pick_mode {
                    if resp.dnd_hover_payload::<DragFiles>().is_some() {
                        self.tree_drop_hover = Some(p.clone());
                        ui.painter().rect_stroke(r, CornerRadius::ZERO, Stroke::new(2.0, accent), egui::StrokeKind::Inside);
                    }
                    if let Some(d) = resp.dnd_release_payload::<DragFiles>() {
                        self.tree_drop = Some((d.0.clone(), p.clone()));
                    }
                }
                let cur = if self.pick_mode { self.picked.as_ref().or(self.dir.as_ref()) == Some(&p) } else { self.dir.as_ref() == Some(&p) };
                if cur {
                    ui.painter().rect_filled(r, CornerRadius::ZERO, accent.gamma_multiply(0.35));
                } else if resp.hovered() {
                    ui.painter().rect_filled(r, CornerRadius::ZERO, t.hover);
                }
                let x0 = r.left() + 10.0 + depth as f32 * 14.0;
                // expand arrow
                let ar = Rect::from_min_size(pos2(x0, r.top()), vec2(14.0, ROW_H));
                let exp = self.expanded.contains(&p);
                let c = ar.center();
                let s = Stroke::new(1.0, t.dim);
                if exp {
                    ui.painter().line_segment([pos2(c.x - 3.5, c.y - 1.5), pos2(c.x, c.y + 2.0)], s);
                    ui.painter().line_segment([pos2(c.x, c.y + 2.0), pos2(c.x + 3.5, c.y - 1.5)], s);
                } else {
                    ui.painter().line_segment([pos2(c.x - 1.5, c.y - 3.5), pos2(c.x + 2.0, c.y)], s);
                    ui.painter().line_segment([pos2(c.x + 2.0, c.y), pos2(c.x - 1.5, c.y + 3.5)], s);
                }
                let g = ui.painter().text(pos2(x0 + 16.0, r.center().y), egui::Align2::LEFT_CENTER, &label, FontId::proportional(13.0), if cur { t.text } else { t.text.gamma_multiply(0.92) });
                if link {
                    // small arrow: a shortcut
                    let (ax, ay) = (g.right() + 6.0, r.center().y + 3.0);
                    let st = Stroke::new(1.0, t.dim);
                    ui.painter().line_segment([pos2(ax, ay), pos2(ax + 6.0, ay - 6.0)], st);
                    ui.painter().line_segment([pos2(ax + 2.0, ay - 6.0), pos2(ax + 6.0, ay - 6.0)], st);
                    ui.painter().line_segment([pos2(ax + 6.0, ay - 6.0), pos2(ax + 6.0, ay - 2.0)], st);
                }
                if resp.clicked() {
                    let hit_arrow = resp.interact_pointer_pos().map(|q| q.x < x0 + 14.0).unwrap_or(false);
                    if hit_arrow {
                        toggle = Some(p.clone());
                    } else {
                        open = Some(p.clone());
                    }
                }
                if resp.double_clicked() {
                    if self.pick_mode {
                        self.tree_add = Some(p.clone());
                    } else {
                        toggle = Some(p.clone());
                    }
                }
                if resp.secondary_clicked() && !self.pick_mode {
                    self.tree_menu = Some(p.clone());
                    self.tree_menu_at = resp.interact_pointer_pos();
                }
            }
        });
        if let Some(p) = toggle {
            if !self.expanded.remove(&p) {
                self.expanded.insert(p);
            }
        }
        if let Some(p) = open {
            self.expanded.insert(p.clone());
            if self.pick_mode {
                self.picked = Some(p);
            } else {
                self.open_dir(p, None, ctx);
            }
        }
    }

    /// Duplicates: only the tree, at the left of `area` (as wide as in Manage). Returns where it is drawn and the
    /// folder double-clicked.
    pub fn tree_panel(&mut self, ui: &mut egui::Ui, area: Rect, t: &Theme, accent: Color32) -> (Rect, Option<PathBuf>) {
        let ctx = ui.ctx().clone();
        while let Ok((p, v)) = self.children_rx.try_recv() {
            self.children_pending.remove(&p);
            self.children.insert(p, v);
        }
        let tree = Rect::from_min_size(area.min, vec2(self.tree_w.min(area.width() - 200.0).max(140.0), area.height()));
        self.pick_mode = true;
        self.tree_ui(ui, tree, t, accent, &ctx);
        self.pick_mode = false;
        let edge = Rect::from_min_max(pos2(tree.right() - 6.0, tree.top()), pos2(tree.right(), tree.bottom()));
        let er = ui.interact(edge, egui::Id::unique("tree_edge_d"), Sense::drag());
        if er.hovered() || er.dragged() {
            ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if er.dragged() {
            self.tree_w = (self.tree_w + er.drag_delta().x).clamp(140.0, (area.width() - 200.0).clamp(140.0, 800.0));
        }
        if er.drag_stopped() {
            self.tree_w_done = true;
        }
        (tree, self.tree_add.take())
    }

    fn rows(&mut self, out: &mut Vec<(usize, String, PathBuf, bool)>, depth: usize, label: String, p: PathBuf, link: bool) {
        let exp = self.expanded.contains(&p);
        out.push((depth, label, p.clone(), link));
        if exp && depth < 40 {
            match self.children.get(&p) {
                Some(kids) => {
                    for (name, k, l) in kids.clone() {
                        self.rows(out, depth + 1, name, k, l);
                    }
                }
                None if self.children_pending.insert(p.clone()) => {
                    let tx = self.children_tx.clone();
                    let repaint = self.repaint.clone();
                    std::thread::spawn(move || {
                        let v = subdirs(&p);
                        let _ = tx.send((p, v));
                        repaint.request_repaint();
                    });
                }
                None => {}
            }
        }
    }

    /// Draws Manage into `area` (below the top bar, above the status bar) and handles its input.
    pub fn ui(&mut self, ui: &mut egui::Ui, area: Rect, t: &Theme, accent: Color32, keys_enabled: bool) -> Act {
        let ctx = ui.ctx().clone();
        let mut act = Act::None;
        // folder listing arrived
        // deleting finished
        if let Some((gone, failed)) = self.del_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.del_rx = None;
            act = self.apply_deleted(gone, failed);
        }
        // the folder changed outside the program: list it again (at most every half second)
        if self.list_rx.is_none() && self.soft_rx.is_none() && self.changed.load(std::sync::atomic::Ordering::Relaxed) {
            let now = ctx.input(|i| i.time);
            if now - self.soft_at > 0.5 {
                self.soft_at = now;
                self.changed.store(false, std::sync::atomic::Ordering::Relaxed);
                if let Some(d) = self.dir.clone() {
                    self.soft_rx = Some(list_folder(d, &ctx));
                }
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            }
        }
        if let Some((dir, items)) = self.soft_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.soft_rx = None;
            if self.dir.as_ref() == Some(&dir) && self.list_rx.is_none() {
                act = self.apply_listing(items);
            }
        }
        if let Some(rx) = &self.list_rx {
            if let Ok((dir, items)) = rx.try_recv() {
                if self.dir.as_ref() == Some(&dir) {
                    self.items = items;
                    self.list_rx = None;
                    self.sort_items();
                    self.children.remove(&dir);
                    if let Some(f) = self.pending_focus.take() {
                        self.select_path(&f);
                    } else if let Some(i) = self.items.iter().position(|i| !i.is_dir) {
                        self.focus = Some(i);
                        self.anchor = Some(i);
                        self.sel = HashSet::from([i]);
                    }
                    act = Act::Focus(self.focus_path());
                }
            }
        }
        // thumbnails that are ready
        for (p, img) in self.thumbs.take() {
            match img {
                Some(img) => {
                    let ci = egui::ColorImage::from_rgba_unmultiplied([img.w as usize, img.h as usize], &img.rgba);
                    let h = ctx.load_texture(p.to_string_lossy(), ci, TextureOptions::LINEAR);
                    self.tex.insert(p, h);
                }
                None => {
                    self.no_thumb.insert(p);
                }
            }
        }
        // subfolders listed for the tree
        while let Ok((p, v)) = self.children_rx.try_recv() {
            self.children_pending.remove(&p);
            self.children.insert(p, v);
        }
        // thumbnails stay on the graphics card only near what is on screen (a 256 px thumbnail is 256 KB)
        if self.tex.len() > 1200 {
            let (a, b) = self.visible;
            let lo = a.saturating_sub(400);
            let hi = (b + 400).min(self.items.len());
            let keep: HashSet<&PathBuf> = self.items[lo.min(hi)..hi].iter().map(|i| &i.path).collect();
            self.tex.retain(|k, _| keep.contains(k));
        }

        let tree = Rect::from_min_size(area.min, vec2(self.tree_w.min(area.width() - 200.0).max(140.0), area.height()));
        self.tree_ui(ui, tree, t, accent, &ctx);
        let mut grid = Rect::from_min_max(pos2(tree.right(), area.top()), area.max);
        if self.force_details {
            // Batch: a title bar as high as the queue's, so the column headers of both are on one line
            let tb = Rect::from_min_size(grid.min, vec2(grid.width(), 30.0));
            let p = ui.painter();
            p.rect_filled(tb, egui::CornerRadius::ZERO, t.bar);
            // the name of the open folder (the whole path of a drive)
            let name = self.dir.as_ref().map(|d| d.file_name().unwrap_or(d.as_os_str()).to_string_lossy().into_owned()).unwrap_or_default();
            let job = egui::text::LayoutJob {
                wrap: egui::text::TextWrapping { max_width: (tb.width() - 24.0).max(10.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') },
                ..egui::text::LayoutJob::simple(name, egui::FontId::proportional(14.5), t.text, f32::INFINITY)
            };
            let gl = p.layout_job(job);
            p.galley(pos2(tb.left() + 12.0, tb.center().y - gl.size().y / 2.0), gl, t.text);
            grid.min.y = tb.bottom();
        }

        // ---- layout of the current view ----
        let mode = self.shown_view();
        if self.last_view != Some(mode) {
            self.last_view = Some(mode);
            self.scroll_to_focus = true;
            self.wheel_anim = None;
        }
        self.probe_dims(&ctx);
        let horizontal = mode == ViewMode::Filmstrip;
        let mut header: Option<Rect> = None;
        self.preview = None;
        let grid_cols = |w: f32, cell: Vec2| {
            let cols = (((w - 16.0) / cell.x).floor() as usize).max(1);
            (cols, ((w - 16.0 - cols as f32 * cell.x) / 2.0).max(0.0) + 8.0)
        };
        let (scroll, cell, cols, pad_x) = match mode {
            ViewMode::Thumbnails => {
                let cell = vec2(self.thumb + 20.0, self.thumb + 38.0);
                let (c, p) = grid_cols(grid.width(), cell);
                (grid, cell, c, p)
            }
            ViewMode::Tiles => {
                let cell = vec2(self.tile + 250.0, self.tile + 14.0);
                let (c, p) = grid_cols(grid.width(), cell);
                (grid, cell, c, p)
            }
            ViewMode::Details => {
                let h = Rect::from_min_size(grid.min, vec2(grid.width(), 26.0));
                header = Some(h);
                let sc = Rect::from_min_max(pos2(grid.left(), h.bottom()), grid.max);
                let w = (self.cols_w.iter().sum::<f32>() + 12.0).max(sc.width() - 16.0);
                (sc, vec2(w, (self.dsize + 6.0).max(22.0)), 1, 8.0)
            }
            ViewMode::Filmstrip => {
                let cell = vec2(self.film + 20.0, self.film + 38.0);
                let sc = Rect::from_min_max(pos2(grid.left(), grid.bottom() - cell.y - 22.0), grid.max);
                self.preview = Some(Rect::from_min_max(grid.min, pos2(grid.right(), sc.top())).shrink(12.0));
                (sc, cell, self.items.len().max(1), 8.0)
            }
        };
        let rows = self.items.len().div_ceil(cols);
        let top = if mode == ViewMode::Details { 2.0 } else { 8.0 };
        // keyboard steps: a row down, a page down
        let nav_cols = if matches!(mode, ViewMode::Details | ViewMode::Filmstrip) { 1 } else { cols };
        let page = if horizontal { ((scroll.width() / cell.x).floor() as usize).max(1) } else { ((scroll.height() / cell.y).floor() as usize).max(1) * nav_cols };
        // scrolling axis: one wheel notch = one row (three in Details, one picture in Filmstrip)
        let (step_len, per_notch) = match mode {
            ViewMode::Filmstrip => (cell.x, 1.0),
            ViewMode::Details => (cell.y, 3.0),
            _ => (cell.y, 1.0),
        };
        let view_len = if horizontal { scroll.width() } else { scroll.height() };
        let content_len = if horizontal { 16.0 + self.items.len() as f32 * cell.x } else { 2.0 * top + rows as f32 * cell.y };

        // ---- keys ----
        let (mut del_perm, mut clear_sel, mut invert, mut toggle_focus) = (false, false, false, false);
        // modifiers of the last movement key (taken from the key event, not from the frame)
        let (mut nav_shift, mut nav_ctrl) = (false, false);
        let (mut nav, mut open_focus, mut up, mut del, mut sel_all, mut copy, mut copy_path, mut show, mut refresh) = (0i64, false, false, false, false, false, false, false, false);
        let mut zoom = 0i32;
        let mut wheel_rows = 0.0f32; // notches (line units)
        let mut wheel_px = 0.0f32; // touchpad (point units)
        let hover = ctx.pointer_hover_pos();
        let over = hover.map(|h| scroll.contains(h)).unwrap_or(false);
        let shift = ctx.input(|i| i.modifiers.shift);
        let ctrl = ctx.input(|i| i.modifiers.ctrl || i.modifiers.command);
        if keys_enabled {
            ctx.input(|i| {
                for e in &i.events {
                    match e {
                        // a held key repeats: fine for moving, not for deleting, opening or copying
                        egui::Event::Key { key, pressed: true, repeat: true, .. } if !matches!(key, Key::ArrowRight | Key::ArrowLeft | Key::ArrowDown | Key::ArrowUp | Key::PageDown | Key::PageUp | Key::Plus | Key::Equals | Key::Minus) => {}
                        egui::Event::Key { key, pressed: true, modifiers, .. } => {
                            let c = modifiers.ctrl || modifiers.command;
                            if matches!(key, Key::ArrowRight | Key::ArrowLeft | Key::ArrowDown | Key::ArrowUp | Key::PageDown | Key::PageUp | Key::Home | Key::End) {
                                nav_shift = modifiers.shift;
                                nav_ctrl = c;
                            }
                            match key {
                                Key::ArrowRight => nav += 1,
                                Key::ArrowLeft => nav -= 1,
                                Key::ArrowDown => nav += nav_cols as i64,
                                Key::ArrowUp => nav -= nav_cols as i64,
                                Key::PageDown => nav += page as i64,
                                Key::PageUp => nav -= page as i64,
                                Key::Home => nav = i64::MIN,
                                Key::End => nav = i64::MAX,
                                Key::Enter => open_focus = true,
                                Key::Backspace => up = true,
                                Key::Delete if modifiers.shift => del_perm = true,
                                Key::Delete => del = true,
                                Key::A if c => sel_all = true,
                                Key::I if c => invert = true,
                                Key::Space if c => toggle_focus = true,
                                Key::Escape => clear_sel = true,
                                Key::C if c && modifiers.shift => copy_path = true,
                                Key::C if c => copy = true,
                                Key::E if c => show = true,
                                Key::F5 => refresh = true,
                                Key::Plus | Key::Equals => zoom += 1,
                                Key::Minus => zoom -= 1,
                                _ => {}
                            }
                        }
                        egui::Event::MouseWheel { delta, modifiers, .. } if over && (modifiers.ctrl || modifiers.command) => {
                            zoom += delta.y.signum() as i32;
                        }
                        egui::Event::MouseWheel { unit, delta, .. } if over => match unit {
                            egui::MouseWheelUnit::Point => wheel_px += delta.y,
                            egui::MouseWheelUnit::Line => wheel_rows += delta.y * per_notch,
                            egui::MouseWheelUnit::Page => wheel_rows += delta.y * (view_len / step_len).floor().max(1.0),
                        },
                        _ => {}
                    }
                }
            });
        }
        if zoom != 0 {
            let (v, lo, hi, step) = self.size_mut();
            *v = (*v + zoom.signum() as f32 * step).clamp(lo, hi);
            self.scroll_to_focus = true;
            self.settings_changed = true;
        }
        if nav != 0 && !self.items.is_empty() {
            let n = self.items.len() as i64;
            let cur = self.focus.map(|f| f as i64).unwrap_or(-1);
            let j = match nav {
                i64::MIN => 0,
                i64::MAX => n - 1,
                d => (cur + d).clamp(0, n - 1),
            } as usize;
            if nav_shift {
                let a = self.anchor.unwrap_or(j);
                self.sel = (a.min(j)..=a.max(j)).collect();
            } else if nav_ctrl {
                // Ctrl + arrows move only the cursor; Ctrl + Space then adds or removes
            } else {
                self.sel = HashSet::from([j]);
                self.anchor = Some(j);
            }
            self.focus = Some(j);
            self.scroll_to_focus = true;
            act = Act::Focus(self.focus_path());
        }
        if sel_all {
            self.sel = (0..self.items.len()).collect();
        }
        if invert {
            self.sel = (0..self.items.len()).filter(|i| !self.sel.contains(i)).collect();
        }
        if toggle_focus {
            if let Some(f) = self.focus {
                if !self.sel.remove(&f) {
                    self.sel.insert(f);
                }
                self.anchor = Some(f);
            }
        }
        if clear_sel {
            self.sel.clear();
        }
        if copy {
            self.copy();
        }
        if copy_path {
            self.copy_path();
        }
        if show {
            if let Some(p) = self.selected_paths().first() {
                platform::show_in_folder(p);
            }
        }
        if refresh {
            if let Some(d) = self.dir.clone() {
                let f = self.focus_path();
                // F5 makes everything again, thumbnails that failed before included
                self.dims.clear();
                self.no_thumb.clear();
                self.tex.clear();
                self.dir = None;
                self.children.clear();
                self.open_dir(d, f, &ctx);
            }
        }
        if del {
            act = self.delete();
        }
        if del_perm {
            let f = self.selected_files();
            if !f.is_empty() {
                act = Act::AskDelete(f, false);
            }
        }
        if up {
            self.go_up(&ctx);
        }
        if open_focus {
            if let Some(it) = self.focus.and_then(|f| self.items.get(f)).cloned() {
                if it.is_dir {
                    self.open_item_dir(&it, &ctx);
                } else {
                    // Enter opens in View (also in Batch, as the menu says)
                    act = Act::View(it.path);
                }
            }
        }

        // ---- Details: column header (click = sort, drag the edges = width) ----
        let ppp = ctx.pixels_per_point();
        let x_base = scroll.left() + pad_x + 6.0;
        if let Some(h) = header {
            ui.painter().rect_filled(h, CornerRadius::ZERO, t.bar);
            let p = ui.painter().with_clip_rect(h);
            let mut x = x_base;
            for (c, name) in COLUMNS.iter().enumerate() {
                let w = self.cols_w[c];
                let cr = Rect::from_min_max(pos2(x - 6.0, h.top()), pos2(x + w - 6.0, h.bottom()));
                let resp = ui.interact(cr.intersect(h), egui::Id::unique(("col", c)), Sense::click());
                if resp.hovered() {
                    p.rect_filled(cr, CornerRadius::ZERO, t.hover);
                }
                if resp.clicked() {
                    self.sort = if self.sort.0 == c { (c, !self.sort.1) } else { (c, false) };
                    self.sort_items();
                    self.settings_changed = true;
                }
                let right = c == 1;
                let tx = if right { x + w - 18.0 } else { x };
                let g = p.text(pos2(tx, h.center().y), if right { egui::Align2::RIGHT_CENTER } else { egui::Align2::LEFT_CENTER }, *name, FontId::proportional(12.5), t.dim);
                if self.sort.0 == c {
                    // small chevron: up = ascending, down = descending
                    let cx = if right { g.left() - 9.0 } else { g.right() + 9.0 };
                    let cy = h.center().y;
                    let d = if self.sort.1 { 1.5 } else { -1.5 };
                    let st = Stroke::new(1.0, t.dim);
                    p.line_segment([pos2(cx - 3.5, cy - d), pos2(cx, cy + d)], st);
                    p.line_segment([pos2(cx, cy + d), pos2(cx + 3.5, cy - d)], st);
                }
                x += w;
                // the edge between this column and the next
                let ex = x - 6.0;
                let lx = (ex * ppp).round() / ppp + 0.5 / ppp;
                p.line_segment([pos2(lx, h.top() + 6.0), pos2(lx, h.bottom() - 6.0)], Stroke::new(1.0 / ppp, t.line));
                let er = ui.interact(Rect::from_min_max(pos2(ex - 3.0, h.top()), pos2(ex + 3.0, h.bottom())).intersect(h), egui::Id::unique(("col_edge", c)), Sense::drag());
                if er.hovered() || er.dragged() {
                    ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
                if er.dragged() {
                    self.cols_w[c] = (self.cols_w[c] + er.drag_delta().x).clamp(50.0, 1200.0);
                }
                if er.drag_stopped() {
                    self.settings_changed = true;
                }
            }
            let ly = (h.bottom() * ppp).floor() / ppp - 0.5 / ppp;
            ui.painter().line_segment([pos2(h.left(), ly), pos2(h.right(), ly)], Stroke::new(1.0 / ppp, t.line));
        }

        // ---- items ----
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(scroll).layout(egui::Layout::top_down(egui::Align::Min)));
        child.set_clip_rect(scroll);
        // the wheel is handled here, the scroll bar by the ScrollArea
        let src = egui::scroll_area::ScrollSource { mouse_wheel: false, ..Default::default() };
        let salt = ("grid", self.dir.clone(), mode as u8);
        let mut sa = if horizontal { egui::ScrollArea::horizontal() } else { egui::ScrollArea::vertical() }.auto_shrink([false, false]).id_salt(salt).scroll_source(src);
        let set_off = |sa: egui::ScrollArea, v: f32| if horizontal { sa.horizontal_scroll_offset(v) } else { sa.vertical_scroll_offset(v) };
        let now = ctx.input(|i| i.time);
        let cur_off = ctx.data(|d| d.get_temp::<f32>(egui::Id::unique("grid_off"))).unwrap_or(0.0);
        let max_off = (content_len - view_len).max(0.0);
        if wheel_rows != 0.0 || wheel_px != 0.0 {
            // continue from where a running animation is heading
            let base = self.wheel_anim.map(|a| a.1).unwrap_or(cur_off);
            let to = if wheel_rows != 0.0 { ((base / step_len).round() - wheel_rows.round()) * step_len } else { base - wheel_px };
            self.wheel_anim = Some((cur_off, to.clamp(0.0, max_off), now));
        }
        if let Some((from, to, t0)) = self.wheel_anim {
            const DUR: f64 = 0.12;
            let k = ((now - t0) / DUR).clamp(0.0, 1.0) as f32;
            let e = 1.0 - (1.0 - k) * (1.0 - k); // ease out
            sa = set_off(sa, from + (to - from) * e);
            if k >= 1.0 {
                self.wheel_anim = None;
            } else {
                ctx.request_repaint();
            }
        }
        if self.scroll_to_focus {
            self.wheel_anim = None;
            if let Some(f) = self.focus {
                let (a, len) = if horizontal { (8.0 + f as f32 * cell.x, cell.x) } else { (top + (f / cols) as f32 * cell.y, cell.y) };
                let new = if a < cur_off { Some(a - top) } else if a + len > cur_off + view_len { Some(a + len - view_len + top) } else { None };
                if let Some(n) = new {
                    sa = set_off(sa, n.clamp(0.0, max_off));
                }
            }
            self.scroll_to_focus = false;
        }
        let mut clicked: Option<(usize, bool)> = None; // (index, double)
        let mut drag_start: Option<usize> = None;
        let mut drop: Option<(Vec<PathBuf>, PathBuf)> = None;
        let mut drop_hover: Option<PathBuf> = None;
        let mut menu_at: Option<egui::Pos2> = None;
        let mut want: Vec<PathBuf> = Vec::new();
        let n_items = self.items.len();
        let mut band_clear = false;
        let mut vis = self.visible;
        let out = sa.show_viewport(&mut child, |ui, vp| {
            let (first, last) = if horizontal {
                ui.set_min_size(vec2(content_len, scroll.height()));
                let f = ((vp.left() - 8.0) / cell.x).floor().max(0.0) as usize;
                (f, (((vp.right() - 8.0) / cell.x).ceil().max(0.0) as usize).min(n_items))
            } else {
                ui.set_min_height(content_len);
                let fr = ((vp.top() - top) / cell.y).floor().max(0.0) as usize;
                let lr = (((vp.bottom() - top) / cell.y).ceil().max(0.0) as usize).min(rows);
                (fr * cols, (lr * cols).min(n_items))
            };
            vis = (first, last);
            let origin = ui.min_rect().min;
            // the empty space: a click clears the selection, a drag selects with a rectangle
            let content = Rect::from_min_size(origin, if horizontal { vec2(content_len, scroll.height()) } else { vec2(scroll.width(), content_len.max(scroll.height())) });
            let bg = ui.interact(content, egui::Id::unique(("grid_bg", mode as u8)), Sense::click_and_drag());
            let item_rect = |i: usize| -> Rect {
                let cr = Rect::from_min_size(pos2(pad_x + (i % cols) as f32 * cell.x, top + (i / cols) as f32 * cell.y), cell);
                if mode == ViewMode::Details { cr.shrink2(vec2(0.0, 1.0)) } else { cr.shrink(3.0) }
            };
            let index_at = |q: egui::Pos2| -> Option<usize> {
                let col = ((q.x - pad_x) / cell.x).floor();
                let row = ((q.y - top) / cell.y).floor();
                if col < 0.0 || row < 0.0 || col as usize >= cols {
                    return None;
                }
                let i = row as usize * cols + col as usize;
                (i < n_items && item_rect(i).contains(q)).then_some(i)
            };
            if bg.clicked() && !ctrl && !shift {
                band_clear = true;
            }
            if bg.drag_started() {
                if let Some(q) = bg.interact_pointer_pos().map(|q| (q - origin).to_pos2()) {
                    let press = ui.input(|i| i.pointer.press_origin()).map(|q| (q - origin).to_pos2()).unwrap_or(q);
                    if index_at(press).is_none() {
                        self.band = Some((press, q, if ctrl { self.sel.clone() } else { HashSet::new() }));
                    }
                }
            }
            if let Some((a, _, base)) = self.band.clone() {
                if let Some(q) = ui.input(|i| i.pointer.latest_pos()) {
                    let b = (q - origin).to_pos2();
                    let br = Rect::from_two_pos(a, b);
                    let mut sel = base;
                    for i in 0..n_items {
                        if item_rect(i).intersects(br) {
                            sel.insert(i);
                        }
                    }
                    self.sel = sel;
                    self.band = Some((a, b, self.band.take().map(|x| x.2).unwrap_or_default()));
                    // scroll when the pointer leaves the area
                    let (lo, hi, p) = if horizontal { (scroll.left(), scroll.right(), q.x) } else { (scroll.top(), scroll.bottom(), q.y) };
                    let d = if p < lo { lo - p } else if p > hi { hi - p } else { 0.0 };
                    if d != 0.0 {
                        let v = d.signum() * (d.abs() * 0.4).clamp(2.0, 40.0);
                        ui.scroll_with_delta(if horizontal { vec2(v, 0.0) } else { vec2(0.0, v) });
                        ui.ctx().request_repaint();
                    }
                }
                if !bg.dragged() {
                    self.band = None;
                }
            }
            for i in first..last {
                let it = &self.items[i];
                let (row, col) = (i / cols, i % cols);
                let cr = Rect::from_min_size(origin + vec2(pad_x + col as f32 * cell.x, top + row as f32 * cell.y), cell);
                let r = if mode == ViewMode::Details { cr.shrink2(vec2(0.0, 1.0)) } else { cr.shrink(3.0) };
                let resp = ui.interact(r, egui::Id::unique(("tile", i)), Sense::click_and_drag());
                // dragging an item takes the selection along (an item outside the selection alone)
                if resp.drag_started() && !it.link {
                    drag_start = Some(i);
                }
                // a folder takes dragged files
                if it.is_dir && !it.link {
                    if resp.dnd_hover_payload::<DragFiles>().is_some() {
                        drop_hover = Some(it.path.clone());
                        ui.painter().rect_stroke(r, CornerRadius::same(3), Stroke::new(2.0, accent), egui::StrokeKind::Inside);
                    }
                    if let Some(d) = resp.dnd_release_payload::<DragFiles>() {
                        drop = Some((d.0.clone(), it.path.clone()));
                    }
                }
                let selected = self.sel.contains(&i);
                let rad = CornerRadius::same(if mode == ViewMode::Details { 2 } else { 4 });
                if selected {
                    ui.painter().rect_filled(r, rad, accent.gamma_multiply(0.35));
                } else if resp.hovered() {
                    ui.painter().rect_filled(r, rad, t.hover);
                }
                if self.focus == Some(i) && selected {
                    ui.painter().rect_stroke(r, rad, Stroke::new(1.0, accent), egui::StrokeKind::Inside);
                }
                let tex = self.tex.get(&it.path);
                let none = self.no_thumb.contains(&it.path);
                let dims = self.dims.get(&it.path).map(|d| format!("{} × {}", d.0, d.1)).unwrap_or_default();
                let need;
                match mode {
                    ViewMode::Thumbnails | ViewMode::Filmstrip => {
                        let sz = if mode == ViewMode::Filmstrip { self.film } else { self.thumb };
                        let img_r = Rect::from_min_size(r.min + vec2(7.0, 7.0), vec2(sz, sz));
                        need = draw_thumb(ui.painter(), it, tex, none, img_r, t, ppp);
                        let g = ui.painter().layout_job(one_line(&it.name, r.width() - 8.0, 12.5, t.text));
                        ui.painter().galley(pos2(r.center().x - g.size().x / 2.0, r.bottom() - 22.0), g, t.text);
                    }
                    ViewMode::Tiles => {
                        let img_r = Rect::from_min_size(pos2(r.left() + 4.0, r.center().y - self.tile / 2.0), vec2(self.tile, self.tile));
                        need = draw_thumb(ui.painter(), it, tex, none, img_r, t, ppp);
                        let x = img_r.right() + 12.0;
                        let w = r.right() - x - 6.0;
                        let mut lines: Vec<(String, f32, Color32)> = vec![(it.name.clone(), 13.5, t.text)];
                        if it.is_dir {
                            lines.push(("Folder".into(), 12.0, t.dim));
                        } else {
                            if !dims.is_empty() {
                                lines.push((dims.clone(), 12.0, t.dim));
                            }
                            lines.push((format!("{}  ·  {}", it.kind(), crate::app::size_text(it.size)), 12.0, t.dim));
                        }
                        if self.tile >= 64.0 {
                            if let Some(d) = date_text(it.modified) {
                                lines.push((d, 12.0, t.dim));
                            }
                        }
                        let lh = 17.0;
                        let mut y = r.center().y - lines.len() as f32 * lh / 2.0;
                        for (txt, size, col) in lines {
                            let g = ui.painter().layout_job(one_line(&txt, w, size, col));
                            ui.painter().galley(pos2(x, y + (lh - g.size().y) / 2.0), g, col);
                            y += lh;
                        }
                    }
                    ViewMode::Details => {
                        let cy = r.center().y;
                        let mut x = origin.x + pad_x + 6.0;
                        let ic = Rect::from_min_size(pos2(x, cy - self.dsize / 2.0), vec2(self.dsize, self.dsize));
                        need = draw_thumb(ui.painter(), it, tex, none, ic, t, ppp);
                        let texts = [
                            it.name.clone(),
                            if it.is_dir { String::new() } else { crate::app::size_text(it.size) },
                            it.kind(),
                            dims.clone(),
                            date_text(it.modified).unwrap_or_default(),
                        ];
                        for (c, txt) in texts.iter().enumerate() {
                            let w = self.cols_w[c];
                            let (tx, tw) = if c == 0 { (x + self.dsize + 8.0, w - self.dsize - 20.0) } else { (x, w - 18.0) };
                            let col = if c == 0 { t.text } else { t.dim };
                            let g = ui.painter().layout_job(one_line(txt, tw.max(8.0), 12.5, col));
                            let gx = if c == 1 { tx + tw - g.size().x } else { tx };
                            ui.painter().galley(pos2(gx, cy - g.size().y / 2.0), g, col);
                            x += w;
                        }
                    }
                }
                if need {
                    want.push(it.path.clone());
                }
                if resp.clicked() {
                    clicked = Some((i, false));
                }
                if resp.double_clicked() {
                    clicked = Some((i, true));
                }
                if resp.secondary_clicked() && !self.sel.contains(&i) {
                    clicked = Some((i, false));
                }
                if resp.secondary_clicked() {
                    menu_at = resp.interact_pointer_pos();
                }
            }
            if let Some((a, b, _)) = &self.band {
                let r = Rect::from_two_pos(origin + a.to_vec2(), origin + b.to_vec2());
                ui.painter().rect_filled(r, CornerRadius::ZERO, accent.gamma_multiply(0.18));
                ui.painter().rect_stroke(r, CornerRadius::ZERO, Stroke::new(1.0, accent), egui::StrokeKind::Inside);
            }
            // thumbnails a little ahead of what is visible
            let ahead = if horizontal { 6 } else { 2 * cols };
            for i in last..(last + ahead).min(n_items) {
                let it = &self.items[i];
                if !it.is_dir && !self.tex.contains_key(&it.path) && !self.no_thumb.contains(&it.path) {
                    want.push(it.path.clone());
                }
            }
        });
        if let Some(i) = drag_start {
            if !self.sel.contains(&i) {
                self.sel = HashSet::from([i]);
                self.anchor = Some(i);
            }
            self.focus = Some(i);
            let mut v: Vec<usize> = self.sel.iter().copied().collect();
            v.sort();
            let paths: Vec<PathBuf> = v.into_iter().filter_map(|k| self.items.get(k)).filter(|it| !it.link).map(|it| it.path.clone()).collect();
            if !paths.is_empty() {
                egui::DragAndDrop::set_payload(&ctx, DragFiles(paths));
            }
        }
        let off = out.state.clamped_offset();
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("grid_off"), if horizontal { off.x } else { off.y }));
        self.thumbs.want(want);
        self.visible = vis;
        if band_clear {
            self.sel.clear();
        }
        if let (Some(pv), true) = (self.preview, self.focus.and_then(|f| self.items.get(f)).map(|i| i.is_dir).unwrap_or(true)) {
            // a folder (or nothing) is focused: nothing to preview
            let _ = pv;
            self.preview = None;
        }
        if self.list_rx.is_some() {
            ui.painter().text(grid.center(), egui::Align2::CENTER_CENTER, "Loading…", FontId::proportional(15.0), t.dim);
        } else if self.items.is_empty() && self.dir.is_some() {
            ui.painter().text(grid.center(), egui::Align2::CENTER_CENTER, "No pictures here", FontId::proportional(15.0), t.dim);
        }

        // the right edge of the tree can be dragged
        let edge = Rect::from_min_max(pos2(tree.right() - 6.0, tree.top()), pos2(tree.right(), tree.bottom()));
        let er = ui.interact(edge, egui::Id::unique("tree_edge"), Sense::drag());
        if er.hovered() || er.dragged() {
            ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if er.dragged() {
            self.tree_w = (self.tree_w + er.drag_delta().x).clamp(140.0, (area.width() - 200.0).clamp(140.0, 800.0));
        }
        if er.drag_stopped() {
            self.tree_w_done = true;
        }
        if let Some((i, double)) = clicked {
            if double {
                if let Some(it) = self.items.get(i).cloned() {
                    if it.is_dir {
                        self.open_item_dir(&it, &ctx);
                        return Act::None;
                    }
                    return Act::Open(it.path);
                }
            }
            if ctrl && shift {
                // Ctrl + Shift + click adds a range to the selection
                let a = self.anchor.unwrap_or(i);
                self.sel.extend(a.min(i)..=a.max(i));
            } else if ctrl {
                if !self.sel.remove(&i) {
                    self.sel.insert(i);
                }
                self.anchor = Some(i);
            } else if shift {
                let a = self.anchor.unwrap_or(i);
                self.sel = (a.min(i)..=a.max(i)).collect();
            } else {
                self.sel = HashSet::from([i]);
                self.anchor = Some(i);
            }
            self.focus = Some(i);
            act = Act::Focus(self.focus_path());
        }
        if let Some(p) = menu_at {
            act = Act::Menu(p);
        }
        // the tree is a drop target too
        if drop_hover.is_none() {
            drop_hover = self.tree_drop_hover.take();
        }
        self.tree_drop_hover = None;
        self.drop_hover = drop_hover;
        if let Some(d) = drop.or_else(|| self.tree_drop.take()) {
            act = Act::Drop(d.0, d.1);
        }
        if let Some(p) = self.tree_menu_at.take() {
            act = Act::TreeMenu(p);
        }
        if let Some(n) = self.clear_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.clear_rx = None;
            self.message = Some(if n == 1 { "1 thumbnail removed".into() } else { format!("{} thumbnails removed", n) });
        }
        act
    }

    /// A command from the right-click menu.
    pub fn menu_command(&mut self, cmd: &str, ctx: &egui::Context) -> Act {
        match cmd {
            "open" => {
                if let Some(it) = self.focus.and_then(|f| self.items.get(f)).cloned() {
                    if it.is_dir {
                        self.open_item_dir(&it, ctx);
                    } else {
                        return Act::View(it.path);
                    }
                }
            }
            "show" => {
                if let Some(p) = self.selected_paths().first() {
                    platform::show_in_folder(p);
                }
            }
            "copy" => self.copy(),
            "path" => self.copy_path(),
            "delete" => return self.delete(),
            "delete_perm" => {
                let f = self.selected_files();
                if !f.is_empty() {
                    return Act::AskDelete(f, false);
                }
            }
            "tree_show" => {
                if let Some(d) = &self.tree_menu {
                    platform::show_in_folder(d);
                }
            }
            "tree_clear" => {
                if let Some(d) = self.tree_menu.clone() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let c = ctx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(crate::thumbs::remove_folder(&d));
                        c.request_repaint();
                    });
                    self.clear_rx = Some(rx);
                }
            }
            _ => {}
        }
        Act::None
    }

    /// Size of the pictures in the current view: (value, smallest, largest, step).
    /// The tree lists its folders again, the folder its files (after files or folders were moved or copied).
    pub fn forget_tree(&mut self) {
        self.children.clear();
        self.changed.store(true, std::sync::atomic::Ordering::Relaxed);
        self.repaint.request_repaint();
    }

    /// The view on screen (Batch always shows Details).
    pub fn shown_view(&self) -> ViewMode {
        if self.force_details { ViewMode::Details } else { self.view }
    }

    pub fn size_mut(&mut self) -> (&mut f32, f32, f32, f32) {
        match self.shown_view() {
            ViewMode::Thumbnails => (&mut self.thumb, 64.0, 256.0, 16.0),
            ViewMode::Tiles => (&mut self.tile, 48.0, 192.0, 16.0),
            ViewMode::Filmstrip => (&mut self.film, 64.0, 192.0, 16.0),
            ViewMode::Details => (&mut self.dsize, 16.0, 64.0, 8.0),
        }
    }

    /// Sorts the items by `sort` (folders first, always by name); the selection stays on the same files.
    pub fn sort_items(&mut self) {
        let sel: HashSet<PathBuf> = self.sel.iter().filter_map(|&i| self.items.get(i)).map(|i| i.path.clone()).collect();
        let focus = self.focus.and_then(|f| self.items.get(f)).map(|i| i.path.clone());
        let anchor = self.anchor.and_then(|f| self.items.get(f)).map(|i| i.path.clone());
        let (col, desc) = self.sort;
        let dims = &self.dims;
        self.items.sort_by(|a, b| {
            use std::cmp::Ordering;
            if a.is_dir != b.is_dir {
                return if a.is_dir { Ordering::Less } else { Ordering::Greater };
            }
            let name = natural_cmp(&a.name, &b.name);
            let o = if a.is_dir {
                match col {
                    4 => a.modified.cmp(&b.modified),
                    _ => name,
                }
            } else {
                match col {
                    1 => a.size.cmp(&b.size),
                    2 => natural_cmp(&a.kind(), &b.kind()),
                    3 => {
                        let px = |i: &Item| dims.get(&i.path).map(|d| d.0 as u64 * d.1 as u64);
                        px(a).cmp(&px(b))
                    }
                    4 => a.modified.cmp(&b.modified),
                    _ => name,
                }
            }
            .then(name);
            if desc { o.reverse() } else { o }
        });
        let pos = |p: &Option<PathBuf>, items: &[Item]| p.as_ref().and_then(|p| items.iter().position(|i| &i.path == p));
        self.focus = pos(&focus, &self.items);
        self.anchor = pos(&anchor, &self.items);
        self.sel = self.items.iter().enumerate().filter(|(_, i)| sel.contains(&i.path)).map(|(n, _)| n).collect();
        self.scroll_to_focus = true;
    }

    /// Reads the picture sizes from the file headers on a worker thread (Details and Tiles show them).
    fn probe_dims(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.dims_rx {
            let mut done = false;
            while let Ok(m) = rx.try_recv() {
                match m {
                    Some(v) => {
                        for (p, d) in v {
                            if let Some(d) = d {
                                self.dims.insert(p, d);
                            }
                        }
                    }
                    None => done = true,
                }
            }
            if done {
                self.dims_rx = None;
                if self.sort.0 == 3 {
                    self.sort_items();
                }
            }
            return;
        }
        if self.list_rx.is_some() || self.dims_dir == self.dir || !matches!(self.view, ViewMode::Details | ViewMode::Tiles) {
            return;
        }
        self.dims_dir = self.dir.clone();
        let list: Vec<PathBuf> = self.items.iter().filter(|i| !i.is_dir && !self.dims.contains_key(&i.path)).map(|i| i.path.clone()).collect();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.dims_stop = stop.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let c = ctx.clone();
        std::thread::spawn(move || {
            let mut batch = Vec::new();
            let mut last = std::time::Instant::now();
            for p in list {
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                let d = crate::decode::probe(&p);
                batch.push((p, d));
                if last.elapsed().as_millis() > 100 {
                    let _ = tx.send(Some(std::mem::take(&mut batch)));
                    c.request_repaint();
                    last = std::time::Instant::now();
                }
            }
            let _ = tx.send(Some(batch));
            let _ = tx.send(None);
            c.request_repaint();
        });
        self.dims_rx = Some(rx);
    }

    pub fn focus_path(&self) -> Option<PathBuf> {
        self.focus.and_then(|f| self.items.get(f)).filter(|i| !i.is_dir).map(|i| i.path.clone())
    }

    pub fn busy(&self) -> bool {
        self.list_rx.is_some() || self.thumbs.busy_any(self.items.iter().map(|i| i.path.as_path()))
    }
}

/// A thumbnail (or the folder picture) fitted into `r`; returns true when the thumbnail still has to be made.
fn draw_thumb(p: &egui::Painter, it: &Item, tex: Option<&TextureHandle>, none: bool, r: Rect, t: &Theme, ppp: f32) -> bool {
    if it.is_dir {
        draw_folder(p, r, t);
        if it.link {
            draw_link(p, r);
        }
    } else if let Some(tex) = tex {
        let s = tex.size_vec2();
        let k = (r.width() / s.x).min(r.height() / s.y).min(1.0);
        let d = s * k;
        let mn = r.center() - d / 2.0;
        let mn = pos2((mn.x * ppp).round() / ppp, (mn.y * ppp).round() / ppp);
        p.image(tex.id(), Rect::from_min_size(mn, d), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    } else if none {
        p.text(r.center(), egui::Align2::CENTER_CENTER, "?", FontId::proportional((r.height() * 0.4).clamp(10.0, 28.0)), t.dim);
    } else {
        return true;
    }
    false
}

/// One line of text cut with "…" at `max_w`.
fn one_line(s: &str, max_w: f32, size: f32, col: Color32) -> egui::text::LayoutJob {
    egui::text::LayoutJob {
        wrap: egui::text::TextWrapping { max_width: max_w, max_rows: 1, break_anywhere: true, overflow_character: Some('…') },
        ..egui::text::LayoutJob::simple(s.to_string(), FontId::proportional(size), col, f32::INFINITY)
    }
}

fn date_text(t: Option<std::time::SystemTime>) -> Option<String> {
    let t = platform::local_time(t?)?;
    Some(format!("{:02}.{:02}.{} {:02}:{:02}", t.2, t.1, t.0, t.3, t.4))
}

/// Shortcut mark at the bottom left of a folder picture (like in Explorer): white box, blue arrow.
fn draw_link(p: &egui::Painter, r: Rect) {
    let w = r.width() * 0.62;
    let s = (w * 0.34).clamp(7.0, 40.0);
    let b = Rect::from_min_size(pos2(r.center().x - w / 2.0, r.center().y + w * 0.04 + w * 0.36 - s), vec2(s, s));
    p.rect_filled(b, CornerRadius::same((s * 0.12) as u8), Color32::from_rgb(250, 250, 250));
    let blue = Color32::from_rgb(0, 110, 200);
    let st = Stroke::new((s * 0.12).max(1.0), blue);
    let (a, z) = (pos2(b.left() + s * 0.28, b.bottom() - s * 0.25), pos2(b.right() - s * 0.25, b.top() + s * 0.28));
    p.line_segment([a, z], st);
    p.line_segment([z, pos2(z.x - s * 0.36, z.y)], st);
    p.line_segment([z, pos2(z.x, z.y + s * 0.36)], st);
}

fn draw_folder(p: &egui::Painter, r: Rect, t: &Theme) {
    let w = r.width() * 0.62;
    let h = w * 0.72;
    let mut b = Rect::from_center_size(r.center() + vec2(0.0, w * 0.04), vec2(w, h));
    // the rounding follows the size: a fixed radius turns a small icon into a blob
    let rad = (h * 0.12).clamp(1.0, 4.0) as u8;
    let mut tab = Rect::from_min_size(b.min - vec2(0.0, h * 0.16), vec2(w * 0.45, h * 0.3));
    if w < 24.0 {
        // small icons on whole pixels, so the edges stay sharp
        let snap = |q: Rect| Rect::from_min_max(q.min.round(), q.max.round());
        b = snap(b);
        tab = snap(tab);
    }
    let col = if t.dark { Color32::from_rgb(150, 125, 70) } else { Color32::from_rgb(214, 178, 96) };
    p.rect_filled(tab, CornerRadius { nw: rad, ne: rad, sw: 0, se: 0 }, col.gamma_multiply(0.85));
    p.rect_filled(b, CornerRadius { nw: 0, ne: rad, sw: rad, se: rad }, col);
}
