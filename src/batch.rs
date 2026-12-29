// Batch mode, right of the folder tree and the folder (both are the Manage view): the queue of files to work
// on, and the settings for converting or renaming them. Files come into the queue by dragging (from the folder,
// the tree or the Explorer) or with the buttons; the queue is not saved.
use crate::config::Theme;
use crate::convert::{self, ConvertSet, Job, Op, Status, FORMATS, OPS};
use crate::decode::is_supported_ext;
use crate::dialog::Choice;
use crate::manage::DragFiles;
use crate::rename::{self, Meta, Problem, RenameSet, STEP_NAMES};
use eframe::egui::{self, pos2, vec2, Color32, CornerRadius, FontId, Key, Rect, Sense, Stroke};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

pub struct QItem {
    pub path: PathBuf,
    pub size: u64,
    pub status: Status,
}

/// Queue rows being dragged to a new place.
#[derive(Clone)]
struct QueueDrag(Vec<usize>);

enum Ask {
    Existing,
    CopyExisting,
}

/// What the rename thread did.
#[derive(Clone, Copy, PartialEq)]
enum RenKind {
    Rename,
    UndoRename,
    Copy,
    UndoCopy,
}

struct RenResult {
    kind: RenKind,
    /// (old, new) for renames, (source, copy) for copies
    done: Vec<(PathBuf, PathBuf)>,
    skipped: usize,
    failed: Vec<(PathBuf, String)>,
}

/// How the last rename is undone: names given back, or the copies removed.
pub enum RenUndo {
    Renames(Vec<(PathBuf, PathBuf)>),
    Copies(Vec<PathBuf>),
}

pub struct Batch {
    pub queue: Vec<QItem>,
    keys: HashSet<PathBuf>,
    pub sel: HashSet<usize>,
    focus: Option<usize>,
    anchor: Option<usize>,
    pub rename_tab: bool,
    pub rn: RenameSet,
    pub cv: ConvertSet,
    rn_step: usize,
    pub subfolders: bool,
    meta: HashMap<PathBuf, Meta>,
    meta_rx: Option<Receiver<Vec<(PathBuf, Meta)>>>,
    pub job: Option<Job>,
    ren_rx: Option<Receiver<RenResult>>,
    /// the last rename: (new name, old name)
    pub undo: Option<RenUndo>,
    /// a rename finished (the app makes it the one Ctrl+Z undoes)
    new_undo: bool,
    add_rx: Option<Receiver<(Vec<PathBuf>, Option<usize>)>>,
    ask: Option<(Choice, Ask)>,
    pub message: Option<String>,
    /// width of the folder (Details) and of the settings panel
    pub folder_w: f32,
    pub set_w: f32,
    pub widths_changed: bool,
    /// Where the Folder, Result and status columns of the queue start (share of the width).
    pub qcols: [f32; 3],
    /// Row height of the queue: the same as the folder's Details rows.
    pub row_h: f32,
    /// Selection rectangle being drawn: where it began (in the list, scrolled with it) and the rows selected before.
    marquee: Option<(egui::Vec2, HashSet<usize>)>,
    /// Right click in the queue: the app shows the menu here.
    pub menu_at: Option<egui::Pos2>,
    avail_sel: Option<usize>,
    /// the format whose settings panel is open, and where its button is
    fmt_open: Option<(usize, egui::Pos2)>,
    list_was_open: bool,
    applied_sel: Option<usize>,
    /// the keyboard belongs to the queue (the last click was there)
    pub keys_queue: bool,
    /// cached names: (queue generation, settings) → (new names, problems) / convert targets
    gen: u64,
    ren_cache: Option<(u64, RenameSet, Vec<String>, HashMap<usize, Problem>)>,
    cv_cache: Option<(u64, ConvertSet, Vec<Vec<(usize, PathBuf)>>, usize, HashSet<usize>)>,
    scroll_to_focus: bool,
}


impl Batch {
    pub fn new(folder_w: f32, set_w: f32, qcols: [f32; 3]) -> Batch {
        Batch {
            queue: Vec::new(),
            keys: HashSet::new(),
            sel: HashSet::new(),
            focus: None,
            anchor: None,
            rename_tab: false,
            rn: RenameSet::default(),
            cv: ConvertSet::default(),
            rn_step: 0,
            subfolders: false,
            meta: HashMap::new(),
            meta_rx: None,
            job: None,
            ren_rx: None,
            undo: None,
            new_undo: false,
            add_rx: None,
            ask: None,
            message: None,
            folder_w,
            set_w,
            widths_changed: false,
            qcols,
            row_h: 30.0,
            marquee: None,
            menu_at: None,
            avail_sel: None,
            fmt_open: None,
            list_was_open: false,
            applied_sel: None,
            keys_queue: false,
            gen: 0,
            ren_cache: None,
            cv_cache: None,
            scroll_to_focus: false,
        }
    }

    pub fn take_new_undo(&mut self) -> bool {
        std::mem::take(&mut self.new_undo)
    }

    pub fn busy(&self) -> bool {
        self.job.is_some() || self.ren_rx.is_some() || self.add_rx.is_some() || self.meta_rx.is_some()
    }

    /// (done, total) while converting
    pub fn progress(&self) -> Option<(usize, usize)> {
        self.job.as_ref().map(|j| (j.finished, j.total))
    }

    /// Adds files and folders (folders: their pictures, with subfolders when chosen) at `at` (None = the end).
    pub fn add(&mut self, paths: Vec<PathBuf>, at: Option<usize>, ctx: &egui::Context) {
        let sub = self.subfolders;
        let (tx, rx) = std::sync::mpsc::channel();
        let c = ctx.clone();
        std::thread::spawn(move || {
            fn walk(d: &Path, sub: bool, out: &mut Vec<PathBuf>, depth: usize) {
                let Ok(rd) = std::fs::read_dir(d) else { return };
                let mut files = Vec::new();
                let mut dirs = Vec::new();
                for e in rd.filter_map(|e| e.ok()) {
                    let p = e.path();
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.starts_with('.') || name.starts_with('$') {
                        continue;
                    }
                    match e.file_type() {
                        Ok(t) if t.is_dir() => dirs.push(p),
                        Ok(_) if p.extension().map(|x| is_supported_ext(&x.to_string_lossy())).unwrap_or(false) => files.push(p),
                        _ => {}
                    }
                }
                let by_name = |a: &PathBuf, b: &PathBuf| crate::app::natural_cmp(&a.file_name().unwrap_or_default().to_string_lossy(), &b.file_name().unwrap_or_default().to_string_lossy());
                files.sort_by(by_name);
                dirs.sort_by(by_name);
                out.extend(files);
                if sub && depth < 32 {
                    for d in dirs {
                        walk(&d, sub, out, depth + 1);
                    }
                }
            }
            let mut out = Vec::new();
            for p in paths {
                if p.is_dir() {
                    walk(&p, sub, &mut out, 0);
                } else if p.extension().map(|x| is_supported_ext(&x.to_string_lossy())).unwrap_or(false) {
                    out.push(p);
                }
            }
            let _ = tx.send((out, at));
            c.request_repaint();
        });
        self.add_rx = Some(rx);
    }

    fn insert(&mut self, paths: Vec<PathBuf>, at: Option<usize>) {
        let mut at = at.unwrap_or(self.queue.len()).min(self.queue.len());
        let first = at;
        let mut n = 0;
        for p in paths {
            if self.keys.insert(p.clone()) {
                let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                self.queue.insert(at, QItem { path: p, size, status: Status::Waiting });
                at += 1;
                n += 1;
            }
        }
        if n > 0 {
            self.sel = (first..first + n).collect();
            self.focus = Some(first);
            self.anchor = Some(first);
            self.changed();
        }
        self.message = Some(match n {
            0 => "Already in the queue".into(),
            1 => "1 file added".into(),
            n => format!("{} files added", n),
        });
    }

    fn changed(&mut self) {
        self.gen += 1;
    }

    pub fn remove_selected(&mut self) {
        if self.job.is_some() {
            return;
        }
        let mut k = 0;
        let sel = std::mem::take(&mut self.sel);
        let keys = &mut self.keys;
        self.queue.retain(|q| {
            let keep = !sel.contains(&k);
            k += 1;
            if !keep {
                keys.remove(&q.path);
            }
            keep
        });
        self.focus = self.focus.map(|f| f.min(self.queue.len().saturating_sub(1))).filter(|_| !self.queue.is_empty());
        if let Some(f) = self.focus {
            self.sel.insert(f);
        }
        self.changed();
    }

    pub fn clear(&mut self) {
        if self.job.is_some() {
            return;
        }
        self.queue.clear();
        self.keys.clear();
        self.sel.clear();
        self.focus = None;
        self.changed();
    }

    fn paths(&self) -> Vec<PathBuf> {
        self.queue.iter().map(|q| q.path.clone()).collect()
    }

    /// Reads dates, sizes and camera names on a worker thread when a template asks for them.
    fn fetch_meta(&mut self, ctx: &egui::Context) {
        let tpl_uses = |s: &str| ["{date}", "{time}", "{w}", "{h}", "{camera}"].iter().any(|t| s.contains(t));
        let need = (self.rename_tab && self.rn.needs_meta()) || (!self.rename_tab && tpl_uses(&self.cv.name_tpl));
        if !need || self.meta_rx.is_some() {
            return;
        }
        let missing: Vec<PathBuf> = self.queue.iter().filter(|q| !self.meta.contains_key(&q.path)).map(|q| q.path.clone()).collect();
        if missing.is_empty() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let c = ctx.clone();
        std::thread::spawn(move || {
            let mut out = Vec::new();
            for p in missing {
                out.push((p.clone(), read_meta(&p)));
                if out.len() >= 64 {
                    if tx.send(std::mem::take(&mut out)).is_err() {
                        return;
                    }
                    c.request_repaint();
                }
            }
            let _ = tx.send(out);
            c.request_repaint();
        });
        self.meta_rx = Some(rx);
    }

    fn rename_plan(&mut self) -> (Vec<String>, HashMap<usize, Problem>) {
        if let Some((g, s, n, p)) = &self.ren_cache {
            if *g == self.gen && *s == self.rn {
                return (n.clone(), p.clone());
            }
        }
        let names: Vec<String> = self.queue.iter().enumerate().map(|(i, q)| rename::new_name(&q.path, i, &self.rn, self.meta.get(&q.path))).collect();
        let targets = self.rename_targets(&names);
        let pr = rename::check(&self.paths(), &targets, !self.rn.copy, |p| p.exists());
        self.ren_cache = Some((self.gen, self.rn.clone(), names.clone(), pr.clone()));
        (names, pr)
    }

    /// Where the files go under their new names: their own folder, or the folder they are copied into.
    fn rename_targets(&self, names: &[String]) -> Vec<PathBuf> {
        let dir = Some(PathBuf::from(convert::clean_path(&self.rn.copy_dir))).filter(|d| self.rn.copy && !d.as_os_str().is_empty());
        self.queue.iter().zip(names).map(|(q, n)| match &dir {
            Some(d) => d.join(n),
            None => q.path.with_file_name(n),
        }).collect()
    }

    /// Targets with the chosen handling of existing files (the screen shows plain names unless numbers are
    /// added); also the queue rows whose targets exist. Cached: the disk is not asked every frame.
    fn shown_plan(&mut self) -> (Vec<Vec<(usize, PathBuf)>>, usize, HashSet<usize>) {
        if let Some((g, s, t, e, x)) = &self.cv_cache {
            if *g == self.gen && *s == self.cv {
                return (t.clone(), *e, x.clone());
            }
        }
        let paths = self.paths();
        let meta = &self.meta;
        let mode = if self.cv.existing == 2 { 2 } else { 1 };
        let (t, e) = convert::plan(&paths, &self.cv, mode, &|p| meta.get(p).cloned());
        let x: HashSet<usize> = if e == 0 { HashSet::new() } else { t.iter().enumerate().filter(|(i, v)| v.iter().any(|q| q.1.exists() && q.1 != paths[*i])).map(|(i, _)| i).collect() };
        self.cv_cache = Some((self.gen, self.cv.clone(), t.clone(), e, x.clone()));
        (t, e, x)
    }

    fn convert_plan(&mut self, existing: u8) -> (Vec<Vec<(usize, PathBuf)>>, usize) {
        if existing != 2 && self.cv.existing != 2 || existing == 2 && self.cv.existing == 2 {
            let (t, e, _) = self.shown_plan();
            return (t, e);
        }
        let paths = self.paths();
        let meta = &self.meta;
        convert::plan(&paths, &self.cv, existing, &|p| meta.get(p).cloned())
    }

    /// Number of problems shown in the queue (rename: name conflicts; convert: files that exist).
    pub fn conflicts(&mut self) -> usize {
        if self.rename_tab { self.rename_plan().1.len() } else { self.shown_plan().2.len() }
    }

    pub fn status_text(&mut self) -> String {
        let n = self.queue.len();
        let bytes: u64 = self.queue.iter().map(|q| q.size).sum();
        let c = self.conflicts();
        let mut s = format!("Queue: {} {}", n, if n == 1 { "file" } else { "files" });
        if c > 0 {
            s += &format!(", {} {}", c, if c == 1 { "conflict" } else { "conflicts" });
        }
        if n > 0 {
            s += &format!(", {}", crate::app::size_text(bytes));
        }
        s
    }

    fn start_convert(&mut self, existing: u8, ctx: &egui::Context) {
        if self.queue.is_empty() || !self.cv.formats.iter().any(|f| f.on) {
            self.message = Some(if self.queue.is_empty() { "The queue is empty".into() } else { "Choose a format".into() });
            return;
        }
        let (targets, _) = self.convert_plan(existing.max(1));
        let items: Vec<(usize, PathBuf, Vec<(usize, PathBuf)>)> = self.queue.iter().enumerate().map(|(i, q)| (i, q.path.clone(), targets[i].clone())).collect();
        for q in self.queue.iter_mut() {
            q.status = Status::Waiting;
        }
        self.job = Some(convert::start(items, self.cv.clone(), existing == 3, ctx.clone()));
    }

    /// The Rename (or Copy) button: asks first when copies would land on existing files.
    fn rename_clicked(&mut self, ctx: &egui::Context) {
        let (_, pr) = self.rename_plan();
        let exists = pr.values().filter(|p| **p == Problem::Exists).count();
        if self.rn.copy && self.rn.existing == 0 && exists > 0 && pr.len() == exists {
            let lines = vec![
                format!("{} of the copies already {}.", exists, if exists == 1 { "exists" } else { "exist" }),
                "Overwrite them, skip them, or save the new ones with a number?".to_string(),
            ];
            self.ask = Some((Choice::new("Files already exist", lines, vec!["Overwrite", "Skip", "Add a number", "Cancel"], 2), Ask::CopyExisting));
            return;
        }
        let ex = if self.rn.existing == 0 { 1 } else { self.rn.existing };
        self.start_rename(ex, ctx);
    }

    /// `existing` (copies only): 1 skip, 2 add a number, 3 overwrite.
    fn start_rename(&mut self, existing: u8, ctx: &egui::Context) {
        let (names, pr) = self.rename_plan();
        // copies onto existing files are handled by `existing`; everything else has to be fixed first
        let blocking = pr.values().filter(|p| !(self.rn.copy && **p == Problem::Exists)).count();
        if blocking > 0 {
            self.message = Some(format!("Fix the {} marked names first", blocking));
            return;
        }
        if self.rn.copy && convert::clean_path(&self.rn.copy_dir).is_empty() {
            self.message = Some("Choose the folder to copy into".into());
            return;
        }
        let targets = self.rename_targets(&names);
        let plan: Vec<(PathBuf, PathBuf)> = self.queue.iter().zip(targets).map(|(q, t)| (q.path.clone(), t)).filter(|(a, b)| a != b).collect();
        if plan.is_empty() {
            self.message = Some("The names do not change".into());
            return;
        }
        let kind = if self.rn.copy { RenKind::Copy } else { RenKind::Rename };
        self.run_renames(plan, kind, existing, ctx);
    }

    fn run_renames(&mut self, plan: Vec<(PathBuf, PathBuf)>, kind: RenKind, existing: u8, ctx: &egui::Context) {
        let (tx, rx) = std::sync::mpsc::channel();
        let c = ctx.clone();
        std::thread::spawn(move || {
            let r = match kind {
                RenKind::Copy => {
                    let (done, skipped, failed) = rename::copy_run(&plan, existing);
                    RenResult { kind, done, skipped: skipped.len(), failed }
                }
                RenKind::UndoCopy => {
                    // the copies go to the Recycle Bin (removed where the drive has none)
                    let mut done = Vec::new();
                    let mut failed = Vec::new();
                    for (p, _) in &plan {
                        let gone = (crate::platform::has_recycle_bin(p) && crate::platform::move_to_trash(p)) || std::fs::remove_file(p).is_ok() || !p.exists();
                        if gone { done.push((p.clone(), p.clone())) } else { failed.push((p.clone(), "cannot remove".to_string())) }
                    }
                    RenResult { kind, done, skipped: 0, failed }
                }
                _ => {
                    let (done, failed) = rename::run(&plan);
                    RenResult { kind, done, skipped: 0, failed }
                }
            };
            let _ = tx.send(r);
            c.request_repaint();
        });
        self.ren_rx = Some(rx);
    }

    /// Undoes the last rename or copy (Ctrl+Z / the Undo button).
    pub fn undo_rename(&mut self, ctx: &egui::Context) -> bool {
        match self.undo.take() {
            Some(RenUndo::Renames(u)) if self.ren_rx.is_none() => {
                self.run_renames(u, RenKind::UndoRename, 0, ctx);
                true
            }
            Some(RenUndo::Copies(u)) if self.ren_rx.is_none() => {
                self.run_renames(u.into_iter().map(|p| (p, PathBuf::new())).collect(), RenKind::UndoCopy, 0, ctx);
                true
            }
            other => {
                self.undo = other;
                false
            }
        }
    }

    fn poll(&mut self) {
        if let Some((paths, at)) = self.add_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.add_rx = None;
            self.insert(paths, at);
            self.scroll_to_focus = true;
        }
        if let Some(rx) = &self.meta_rx {
            loop {
                match rx.try_recv() {
                    Ok(v) => {
                        for (p, m) in v {
                            self.meta.insert(p, m);
                        }
                        self.gen += 1;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(_) => {
                        self.meta_rx = None;
                        break;
                    }
                }
            }
        }
        if let Some(r) = self.ren_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.ren_rx = None;
            let RenResult { kind, done, skipped, failed } = r;
            match kind {
                RenKind::Rename | RenKind::UndoRename => {
                    // the queue follows the files to their new names
                    let map: HashMap<PathBuf, PathBuf> = done.iter().cloned().collect();
                    for q in self.queue.iter_mut() {
                        if let Some(n) = map.get(&q.path) {
                            self.keys.remove(&q.path);
                            q.path = n.clone();
                            self.keys.insert(n.clone());
                            q.status = if kind == RenKind::UndoRename { Status::Waiting } else { Status::Done(1) };
                        }
                    }
                }
                RenKind::Copy => {
                    let made: HashSet<&PathBuf> = done.iter().map(|d| &d.0).collect();
                    for q in self.queue.iter_mut() {
                        if made.contains(&q.path) {
                            q.status = Status::Done(1);
                        }
                    }
                }
                RenKind::UndoCopy => {
                    for q in self.queue.iter_mut() {
                        q.status = Status::Waiting;
                    }
                }
            }
            for (p, e) in &failed {
                if let Some(q) = self.queue.iter_mut().find(|q| &q.path == p) {
                    q.status = Status::Failed(e.clone());
                }
            }
            if matches!(kind, RenKind::Rename | RenKind::Copy) {
                self.undo = Some(if kind == RenKind::Rename { RenUndo::Renames(done.iter().map(|(a, b)| (b.clone(), a.clone())).collect()) } else { RenUndo::Copies(done.iter().map(|d| d.1.clone()).collect()) });
                self.new_undo = true;
                if self.rn.remove_done {
                    let gone: HashSet<PathBuf> = done.iter().map(|d| if kind == RenKind::Rename { d.1.clone() } else { d.0.clone() }).collect();
                    let keys = &mut self.keys;
                    self.queue.retain(|q| {
                        let keep = !gone.contains(&q.path);
                        if !keep {
                            keys.remove(&q.path);
                        }
                        keep
                    });
                    self.sel.clear();
                    self.focus = None;
                }
            }
            self.meta.clear();
            self.changed();
            let n = done.len();
            let what = match kind {
                RenKind::Rename => "Renamed",
                RenKind::Copy => "Copied",
                _ => "Undone:",
            };
            let mut m = format!("{} {} {}", what, n, if n == 1 { "file" } else { "files" });
            if skipped > 0 {
                m += &format!(", {} skipped", skipped);
            }
            if !failed.is_empty() {
                m += &format!(", {} failed ({})", failed.len(), failed[0].1);
            }
            self.message = Some(m);
        }
        let mut finished = None;
        if let Some(j) = self.job.as_mut() {
            while let Ok((i, st)) = j.rx.try_recv() {
                match &st {
                    Status::Working => j.running += 1,
                    _ => {
                        j.finished += 1;
                        j.running = j.running.saturating_sub(1);
                    }
                }
                if let Some(q) = self.queue.get_mut(i) {
                    q.status = st;
                }
            }
            let stopped = j.stop.load(std::sync::atomic::Ordering::Relaxed);
            if j.finished >= j.total || (stopped && j.running == 0) {
                finished = Some((j.finished, stopped));
            }
        }
        if let Some((n, stopped)) = finished {
            self.job = None;
            let failed = self.queue.iter().filter(|q| matches!(q.status, Status::Failed(_))).count();
            let skipped = self.queue.iter().filter(|q| q.status == Status::Skipped).count();
            let mut m = format!("{} {} converted", n - failed - skipped, if n - failed - skipped == 1 { "file" } else { "files" });
            if skipped > 0 {
                m += &format!(", {} skipped", skipped);
            }
            if failed > 0 {
                m += &format!(", {} failed", failed);
            }
            if stopped {
                m += " (stopped)";
            }
            self.message = Some(m);
            self.changed();
        }
    }

    /// Draws the queue and the settings into `area`; `left` is the folder and tree area (its width can be dragged
    /// at its right edge). `sel` / `dir`: the selection and the folder shown on the left.
    pub fn ui(&mut self, ui: &mut egui::Ui, area: Rect, t: &Theme, acc: Color32, keys: bool) {
        let ctx = ui.ctx().clone();
        self.poll();
        self.fetch_meta(&ctx);
        if self.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        let set_w = self.set_w.clamp(360.0, (area.width() - 300.0).max(360.0));
        let qr = Rect::from_min_max(area.min, pos2(area.right() - set_w, area.bottom()));
        let sr = Rect::from_min_max(pos2(qr.right(), area.top()), area.max);
        // who gets the keys: the queue after a click into it, the folder after a click there
        if let Some(p) = ctx.input(|i| if i.pointer.any_pressed() { i.pointer.interact_pos() } else { None }) {
            if qr.contains(p) {
                self.keys_queue = true;
            } else if p.x < qr.left() && p.y > area.top() {
                self.keys_queue = false;
            }
        }
        self.queue_ui(ui, qr, t, acc, keys && self.keys_queue);
        self.settings_ui(ui, sr, t, acc);
        // the edges: folder | queue (changes the folder width) and queue | settings
        for (k, x) in [(0, qr.left()), (1, qr.right())] {
            let er = Rect::from_min_max(pos2(x - 3.0, area.top()), pos2(x + 3.0, area.bottom()));
            let r = ui.interact(er, egui::Id::unique(("batch_edge", k)), Sense::drag());
            if r.hovered() || r.dragged() {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if r.dragged() {
                let d = r.drag_delta().x;
                if k == 0 {
                    self.folder_w = (self.folder_w + d).clamp(260.0, 1400.0);
                } else {
                    self.set_w = (set_w - d).clamp(360.0, 900.0);
                }
            }
            if r.drag_stopped() {
                self.widths_changed = true;
            }
            ui.painter().line_segment([pos2(x, area.top()), pos2(x, area.bottom())], Stroke::new(1.0, t.line));
        }
        if let Some((c, k)) = self.ask.as_mut() {
            if let Some(a) = c.ui(&ctx, t, acc) {
                let kind = std::mem::replace(k, Ask::Existing);
                self.ask = None;
                // Overwrite, Skip, Add a number, Cancel
                if a < 3 {
                    let ex = [3u8, 1, 2][a];
                    match kind {
                        Ask::Existing => self.start_convert(ex, &ctx),
                        Ask::CopyExisting => self.start_rename(ex, &ctx),
                    }
                }
            }
        }
    }

    fn queue_ui(&mut self, ui: &mut egui::Ui, r: Rect, t: &Theme, acc: Color32, keys: bool) {
        let ctx = ui.ctx().clone();
        let p = ui.painter().clone();
        p.rect_filled(r, CornerRadius::ZERO, t.bg);
        // title bar
        let tb = Rect::from_min_size(r.min, vec2(r.width(), 30.0));
        p.rect_filled(tb, CornerRadius::ZERO, t.bar);
        let g = p.text(pos2(tb.left() + 12.0, tb.center().y), egui::Align2::LEFT_CENTER, "Queue", FontId::proportional(14.5), t.text);
        let conflicts = self.conflicts();
        let sub = if self.queue.is_empty() {
            String::new()
        } else if conflicts > 0 {
            format!("{} files  ·  {} conflicts", self.queue.len(), conflicts)
        } else {
            format!("{} files", self.queue.len())
        };
        p.text(pos2(g.right() + 10.0, tb.center().y), egui::Align2::LEFT_CENTER, sub, FontId::proportional(12.0), t.dim);
        // "with subfolders" for folders dropped here
        let cb = Rect::from_min_max(pos2(tb.right() - 108.0, tb.top()), pos2(tb.right() - 8.0, tb.bottom()));
        if cb.left() > g.right() + 120.0 {
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(cb).layout(egui::Layout::left_to_right(egui::Align::Center)));
            c.checkbox(&mut self.subfolders, egui::RichText::new("Subfolders").size(12.5)).on_hover_text("Folders are added with their subfolders");
        }
        // column header
        let hr = Rect::from_min_size(pos2(r.left(), tb.bottom()), vec2(r.width(), 26.0)); // as high as the folder's header
        let w = r.width() - 16.0;
        // the header looks like the folder's: its colour, the edges, the line under it
        p.rect_filled(hr, CornerRadius::ZERO, t.bar);
        let ppp = ctx.pixels_per_point();
        // column edges can be dragged
        for k in 0..3 {
            let x = ((r.left() + 12.0 + self.qcols[k] * w - 6.0) * ppp).round() / ppp + 0.5 / ppp;
            let er = Rect::from_min_max(pos2(x - 4.0, hr.top()), pos2(x + 4.0, hr.bottom()));
            let resp = ui.interact(er, egui::Id::unique(("qcol", k)), Sense::drag()).on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            if resp.dragged() {
                // every column keeps at least 48 px
                let m = (48.0 / w).min(0.2);
                let lo = if k == 0 { m } else { self.qcols[k - 1] + m };
                let hi = if k == 2 { 1.0 - m } else { self.qcols[k + 1] - m };
                self.qcols[k] = (self.qcols[k] + resp.drag_delta().x / w).clamp(lo, hi);
            }
            if resp.drag_stopped() {
                self.widths_changed = true;
            }
            let col = if resp.hovered() || resp.dragged() { t.dim } else { t.line };
            p.line_segment([pos2(x, hr.top() + 6.0), pos2(x, hr.bottom() - 6.0)], Stroke::new(1.0 / ppp, col));
        }
        let q = self.qcols;
        let cols = [(0.0, q[0], "Name"), (q[0], q[1] - q[0], "Folder"), (q[1], q[2] - q[1], "Result")];
        for (k, cw, name) in cols {
            let job = egui::text::LayoutJob {
                wrap: egui::text::TextWrapping { max_width: (cw * w - 8.0).max(10.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') },
                ..egui::text::LayoutJob::simple(name.to_string(), FontId::proportional(12.5), t.dim, f32::INFINITY)
            };
            let gl = ui.painter().layout_job(job);
            p.galley(pos2(r.left() + 12.0 + k * w, hr.center().y - gl.size().y / 2.0), gl, t.dim);
        }
        let ly = (hr.bottom() * ppp).floor() / ppp - 0.5 / ppp;
        p.line_segment([pos2(hr.left(), ly), pos2(hr.right(), ly)], Stroke::new(1.0 / ppp, t.line));
        let list = Rect::from_min_max(pos2(r.left(), hr.bottom()), r.max);
        // keys
        let n = self.queue.len();
        if keys && n > 0 && !ctx.egui_wants_keyboard_input() {
            let (mut nav, mut shift) = (0i64, false);
            let mut del = false;
            let mut all = false;
            ctx.input(|i| {
                for e in &i.events {
                    if let egui::Event::Key { key, pressed: true, modifiers, .. } = e {
                        shift = modifiers.shift;
                        match key {
                            Key::ArrowDown => nav += 1,
                            Key::ArrowUp => nav -= 1,
                            Key::PageDown => nav += 20,
                            Key::PageUp => nav -= 20,
                            Key::Home => nav = i64::MIN,
                            Key::End => nav = i64::MAX,
                            Key::Delete => del = true,
                            Key::A if modifiers.ctrl || modifiers.command => all = true,
                            Key::Escape => self.sel.clear(),
                            _ => {}
                        }
                    }
                }
            });
            if nav != 0 {
                let cur = self.focus.map(|f| f as i64).unwrap_or(-1);
                let j = match nav {
                    i64::MIN => 0,
                    i64::MAX => n as i64 - 1,
                    d => (cur + d).clamp(0, n as i64 - 1),
                } as usize;
                if shift {
                    let a = self.anchor.unwrap_or(j);
                    self.sel = (a.min(j)..=a.max(j)).collect();
                } else {
                    self.sel = HashSet::from([j]);
                    self.anchor = Some(j);
                }
                self.focus = Some(j);
                self.scroll_to_focus = true;
            }
            if all {
                self.sel = (0..n).collect();
            }
            if del {
                self.remove_selected();
            }
        }
        // names to show
        let (names, problems) = if self.rename_tab {
            let (n, p) = self.rename_plan();
            let copy_ex = if self.rn.copy { self.rn.existing } else { 0 };
            let text = |v: &Problem| match (v, copy_ex) {
                (Problem::Exists, 1) => "will be skipped".to_string(),
                (Problem::Exists, 2) => "gets a number".to_string(),
                (Problem::Exists, 3) => "will be overwritten".to_string(),
                _ => v.text().to_string(),
            };
            (n, p.into_iter().map(|(k, v)| (k, text(&v))).collect::<HashMap<usize, String>>())
        } else {
            let (tg, _, exists) = self.shown_plan();
            let n = tg
                .iter()
                .map(|v| match v.len() {
                    0 => String::new(),
                    1 => v[0].1.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default(),
                    k => format!("{}  +{}", v[0].1.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default(), k - 1),
                })
                .collect();
            let p = exists.into_iter().map(|i| (i, if self.cv.existing == 1 { "will be skipped".to_string() } else { "exists".to_string() })).collect();
            (n, p)
        };
        // rows (after the keys: Delete may have removed some)
        let n = self.queue.len();
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list).layout(egui::Layout::top_down(egui::Align::Min)));
        child.set_clip_rect(list);
        let mut sa = egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("queue");
        if self.scroll_to_focus {
            if let Some(f) = self.focus {
                let off = ctx.data(|d| d.get_temp::<f32>(egui::Id::unique("queue_off"))).unwrap_or(0.0);
                let y = f as f32 * self.row_h;
                if y < off {
                    sa = sa.vertical_scroll_offset(y);
                } else if y + self.row_h > off + list.height() {
                    sa = sa.vertical_scroll_offset(y + self.row_h - list.height());
                }
            }
            self.scroll_to_focus = false;
        }
        // a selection rectangle pulled past the top or bottom scrolls the list
        if self.marquee.is_some() {
            if let Some(q) = ctx.input(|i| i.pointer.latest_pos()) {
                let off = ctx.data(|d| d.get_temp::<f32>(egui::Id::unique("queue_off"))).unwrap_or(0.0);
                let d = if q.y < list.top() { -(list.top() - q.y).min(40.0) } else if q.y > list.bottom() { (q.y - list.bottom()).min(40.0) } else { 0.0 };
                if d != 0.0 {
                    sa = sa.vertical_scroll_offset((off + d).max(0.0));
                    ctx.request_repaint();
                }
            }
        }
        let ctrl = ctx.input(|i| i.modifiers.ctrl || i.modifiers.command);
        let shift_held = ctx.input(|i| i.modifiers.shift);
        let mut click: Option<usize> = None;
        let mut drag_rows: Option<usize> = None;
        let mut drop_at: Option<usize> = None;
        let out = sa.show_viewport(&mut child, |ui, vp| {
            let content = Rect::from_min_size(ui.min_rect().min, vec2(list.width(), (n as f32 * self.row_h).max(list.height())));
            ui.set_min_height(n as f32 * self.row_h);
            let origin = ui.min_rect().min;
            // the whole list is a drop target: files from the folder or the tree, rows being moved
            let bg = ui.interact(content, egui::Id::unique("queue_bg"), Sense::click_and_drag());
            if bg.clicked() && !ctrl && !shift_held {
                self.sel.clear();
            }
            if bg.secondary_clicked() {
                self.menu_at = ui.input(|i| i.pointer.interact_pos());
            }
            let press = ui.input(|i| i.pointer.press_origin());
            let mut start_marquee = bg.drag_started();
            let pointer = ui.input(|i| i.pointer.latest_pos());
            let hover_files = bg.dnd_hover_payload::<DragFiles>().is_some() || egui::DragAndDrop::payload::<DragFiles>(ui.ctx()).is_some() && pointer.map(|q| list.contains(q)).unwrap_or(false);
            let hover_rows = egui::DragAndDrop::payload::<QueueDrag>(ui.ctx()).is_some() && pointer.map(|q| list.contains(q)).unwrap_or(false);
            if hover_files || hover_rows {
                if let Some(q) = pointer {
                    let k = (((q.y - origin.y) / self.row_h).round().max(0.0) as usize).min(n);
                    drop_at = Some(k);
                    let y = origin.y + k as f32 * self.row_h;
                    ui.painter().line_segment([pos2(list.left() + 6.0, y), pos2(list.right() - 6.0, y)], Stroke::new(2.0, acc));
                }
            }
            let c0w = |c: f32| (c * w - 8.0).max(10.0);
            let first = ((vp.top() / self.row_h).floor().max(0.0) as usize).min(n);
            let last = ((vp.bottom() / self.row_h).ceil().max(0.0) as usize).min(n);
            for i in first..last {
                let q = &self.queue[i];
                let rr = Rect::from_min_size(origin + vec2(0.0, i as f32 * self.row_h), vec2(list.width(), self.row_h)).shrink2(vec2(6.0, 1.0));
                let resp = ui.interact(rr, egui::Id::unique(("qrow", i)), Sense::click_and_drag());
                let selected = self.sel.contains(&i);
                if selected {
                    ui.painter().rect_filled(rr, CornerRadius::same(2), acc.gamma_multiply(0.35));
                } else if resp.hovered() {
                    ui.painter().rect_filled(rr, CornerRadius::same(2), t.hover);
                }
                if self.focus == Some(i) && selected {
                    ui.painter().rect_stroke(rr, CornerRadius::same(2), Stroke::new(1.0, acc), egui::StrokeKind::Inside);
                }
                if resp.clicked() {
                    click = Some(i);
                }
                if resp.secondary_clicked() {
                    if !self.sel.contains(&i) {
                        self.sel = HashSet::from([i]);
                        self.anchor = Some(i);
                    }
                    self.focus = Some(i);
                    self.menu_at = ui.input(|i| i.pointer.interact_pos());
                }
                let cy = rr.center().y;
                let name = q.path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
                if resp.drag_started() {
                    // as in Explorer: pulled by the name the rows move, pulled from elsewhere a rectangle selects
                    let nw = ui.painter().layout_no_wrap(name.clone(), FontId::proportional(12.5), t.text).size().x.min(c0w(self.qcols[0]));
                    let on_name = press.map(|p| p.x >= list.left() + 8.0 && p.x <= list.left() + 12.0 + nw + 4.0).unwrap_or(false);
                    if on_name {
                        drag_rows = Some(i);
                    } else {
                        start_marquee = true;
                    }
                }
                let folder = q.path.parent().and_then(|d| d.file_name()).map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
                let problem = problems.get(&i);
                let (st, st_col) = match &q.status {
                    Status::Waiting => (problem.cloned().unwrap_or_default(), Color32::from_rgb(230, 160, 40)),
                    Status::Working => ("working…".to_string(), t.dim),
                    Status::Done(_) => ("done".to_string(), Color32::from_rgb(90, 190, 110)),
                    Status::Skipped => ("skipped".to_string(), t.dim),
                    Status::Failed(e) => (e.clone(), Color32::from_rgb(230, 100, 90)),
                };
                let c = self.qcols;
                let cells = [
                    (0.0, c[0], name, t.text),
                    (c[0], c[1] - c[0], folder, t.dim),
                    (c[1], c[2] - c[1], names.get(i).cloned().unwrap_or_default(), if problem.is_some() && q.status == Status::Waiting { Color32::from_rgb(230, 160, 40) } else { t.text }),
                    (c[2], 1.0 - c[2], st.clone(), st_col),
                ];
                for (x, cw, text, col) in cells {
                    let job = egui::text::LayoutJob {
                        wrap: egui::text::TextWrapping { max_width: (cw * w - 8.0).max(10.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') },
                        ..egui::text::LayoutJob::simple(text, FontId::proportional(12.5), col, f32::INFINITY)
                    };
                    let gl = ui.painter().layout_job(job);
                    ui.painter().galley(pos2(list.left() + 12.0 + x * w, cy - gl.size().y / 2.0), gl, col);
                }
                if let Status::Failed(e) = &q.status {
                    resp.clone().on_hover_text(e.as_str());
                }
            }
            // the selection rectangle
            if start_marquee {
                if let Some(p0) = press {
                    let base = if ctrl { self.sel.clone() } else { HashSet::new() };
                    self.marquee = Some((p0 - origin, base));
                }
            }
            if let Some((start, base)) = &self.marquee {
                if ui.input(|i| i.pointer.primary_down()) {
                    if let Some(q) = pointer {
                        let a = origin + *start;
                        let rr = Rect::from_two_pos(a, q);
                        let lo = (((rr.top() - origin.y) / self.row_h).floor().max(0.0) as usize).min(n);
                        let hi = (((rr.bottom() - origin.y) / self.row_h).ceil().max(0.0) as usize).min(n);
                        let mut sel = base.clone();
                        sel.extend(lo..hi);
                        if hi > lo {
                            self.focus = Some(if q.y >= a.y { hi - 1 } else { lo });
                        }
                        self.sel = sel;
                        ui.painter().rect_filled(rr, CornerRadius::ZERO, acc.gamma_multiply(0.15));
                        ui.painter().rect_stroke(rr, CornerRadius::ZERO, Stroke::new(1.0, acc), egui::StrokeKind::Inside);
                    }
                } else {
                    self.marquee = None;
                }
            }
            // let go
            if ui.input(|i| i.pointer.any_released()) && pointer.map(|q| list.contains(q)).unwrap_or(false) {
                // take_payload takes any payload: ask for the type first
                if egui::DragAndDrop::has_payload_of_type::<DragFiles>(ui.ctx()) {
                    if let Some(d) = egui::DragAndDrop::take_payload::<DragFiles>(ui.ctx()) {
                        let at = drop_at;
                        self.add(d.0.clone(), at, ui.ctx());
                    }
                } else if let Some(d) = egui::DragAndDrop::has_payload_of_type::<QueueDrag>(ui.ctx()).then(|| egui::DragAndDrop::take_payload::<QueueDrag>(ui.ctx())).flatten() {
                    if let Some(at) = drop_at {
                        self.move_rows(&d.0, at);
                    }
                }
            }
        });
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("queue_off"), out.state.clamped_offset().y));
        if let Some(i) = click {
            if ctrl {
                if !self.sel.remove(&i) {
                    self.sel.insert(i);
                }
                self.anchor = Some(i);
            } else if shift_held {
                let a = self.anchor.unwrap_or(i);
                self.sel = (a.min(i)..=a.max(i)).collect();
            } else {
                self.sel = HashSet::from([i]);
                self.anchor = Some(i);
            }
            self.focus = Some(i);
        }
        if let Some(i) = drag_rows.filter(|_| self.job.is_none()) {
            if !self.sel.contains(&i) {
                self.sel = HashSet::from([i]);
                self.anchor = Some(i);
                self.focus = Some(i);
            }
            let mut v: Vec<usize> = self.sel.iter().copied().collect();
            v.sort();
            egui::DragAndDrop::set_payload(&ctx, QueueDrag(v));
        }
        if self.queue.is_empty() && self.add_rx.is_none() {
            p.text(list.center(), egui::Align2::CENTER_CENTER, "Drag pictures or folders here", FontId::proportional(14.0), t.dim);
        } else if self.add_rx.is_some() {
            p.text(list.center(), egui::Align2::CENTER_CENTER, "Adding…", FontId::proportional(14.0), t.dim);
        }
    }

    fn move_rows(&mut self, rows: &[usize], at: usize) {
        if self.job.is_some() || rows.is_empty() {
            return;
        }
        let set: HashSet<usize> = rows.iter().copied().collect();
        let before = rows.iter().filter(|&&r| r < at).count();
        let mut moving = Vec::new();
        let mut rest = Vec::new();
        for (i, q) in std::mem::take(&mut self.queue).into_iter().enumerate() {
            if set.contains(&i) {
                moving.push(q);
            } else {
                rest.push(q);
            }
        }
        let k = (at - before).min(rest.len());
        let n = moving.len();
        rest.splice(k..k, moving);
        self.queue = rest;
        self.sel = (k..k + n).collect();
        self.focus = Some(k);
        self.anchor = Some(k);
        self.changed();
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui, r: Rect, t: &Theme, acc: Color32) {
        let ctx = ui.ctx().clone();
        ui.painter().rect_filled(r, CornerRadius::ZERO, t.panel);
        // tabs
        let mut x = r.left() + 18.0;
        for (label, ren) in [("Convert", false), ("Rename", true)] {
            let g = ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(15.0), t.text);
            let tr = Rect::from_min_size(pos2(x - 6.0, r.top() + 6.0), vec2(g.size().x + 12.0, 30.0));
            let resp = ui.interact(tr, egui::Id::unique(("btab", label)), Sense::click());
            let active = self.rename_tab == ren;
            let col = if active { t.text } else if resp.hovered() { t.text } else { t.dim };
            ui.painter().galley(pos2(x, tr.center().y - g.size().y / 2.0), g.clone(), col);
            if active {
                ui.painter().rect_filled(Rect::from_min_size(pos2(x - 2.0, tr.bottom() - 2.0), vec2(g.size().x + 4.0, 2.0)), CornerRadius::ZERO, acc);
            }
            if resp.clicked() && self.job.is_none() {
                self.rename_tab = ren;
                self.changed();
            }
            x += g.size().x + 28.0;
        }
        ui.painter().line_segment([pos2(r.left() + 10.0, r.top() + 37.5), pos2(r.right() - 10.0, r.top() + 37.5)], Stroke::new(1.0, t.line));
        let body = Rect::from_min_max(pos2(r.left() + 18.0, r.top() + 46.0), pos2(r.right() - 14.0, r.bottom() - 54.0));
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(egui::Layout::top_down(egui::Align::Min)));
        c.set_clip_rect(body.expand2(vec2(4.0, 0.0)));
        egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt(("bset", self.rename_tab)).show(&mut c, |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            let running = self.job.is_some();
            ui.add_enabled_ui(!running, |ui| {
                if self.rename_tab {
                    self.rename_ui(ui, t);
                } else {
                    self.convert_ui(ui, t);
                }
            });
        });
        // bottom buttons
        let by = r.bottom() - 42.0;
        let big = |ui: &mut egui::Ui, rect: Rect, label: &str, primary: bool, enabled: bool| -> egui::Response {
            let resp = ui.interact(rect, egui::Id::unique(("bbig", label)), if enabled { Sense::click() } else { Sense::hover() });
            let fill = if !enabled {
                t.hover.gamma_multiply(0.6)
            } else if primary {
                if resp.hovered() { acc.gamma_multiply(1.15) } else { acc }
            } else if resp.hovered() {
                t.line
            } else {
                t.hover
            };
            ui.painter().rect_filled(rect, CornerRadius::same(4), fill);
            let col = if !enabled { t.dim } else if primary { Color32::WHITE } else { t.text };
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, label, FontId::proportional(13.5), col);
            resp
        };
        let main = Rect::from_min_size(pos2(r.right() - 18.0 - 110.0, by), vec2(110.0, 30.0));
        let second = Rect::from_min_size(pos2(main.left() - 10.0 - 110.0, by), vec2(110.0, 30.0));
        if self.rename_tab {
            if big(ui, second, "Undo", false, self.undo.is_some() && self.ren_rx.is_none()).on_hover_text("Ctrl+Z").clicked() {
                self.undo_rename(&ctx);
            }
            if big(ui, main, if self.rn.copy { "Copy" } else { "Rename" }, true, !self.queue.is_empty() && self.ren_rx.is_none()).clicked() {
                self.rename_clicked(&ctx);
            }
        } else {
            let running = self.job.is_some();
            if big(ui, second, "Stop", false, running).clicked() {
                if let Some(j) = &self.job {
                    j.stop.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            if big(ui, main, "Start", true, !running && !self.queue.is_empty()).clicked() {
                let (_, exists, _) = self.shown_plan();
                match self.cv.existing {
                    0 if exists > 0 => {
                        let lines = vec![
                            format!("{} of the files to be written already {}.", exists, if exists == 1 { "exists" } else { "exist" }),
                            "Overwrite them, skip them, or save the new ones with a number?".to_string(),
                        ];
                        self.ask = Some((Choice::new("Files already exist", lines, vec!["Overwrite", "Skip", "Add a number", "Cancel"], 2), Ask::Existing));
                    }
                    0 => self.start_convert(1, &ctx),
                    e => self.start_convert(e, &ctx),
                }
            }
            if let Some((done, total)) = self.progress() {
                // progress bar left of the buttons
                let pr = Rect::from_min_max(pos2(r.left() + 18.0, by + 12.0), pos2(second.left() - 16.0, by + 18.0));
                if pr.width() > 40.0 {
                    ui.painter().rect_filled(pr, CornerRadius::same(3), t.track);
                    let k = done as f32 / total.max(1) as f32;
                    ui.painter().rect_filled(Rect::from_min_size(pr.min, vec2(pr.width() * k, pr.height())), CornerRadius::same(3), acc);
                    ui.painter().text(pos2(pr.left(), pr.top() - 4.0), egui::Align2::LEFT_BOTTOM, format!("{} / {}", done, total), FontId::proportional(12.0), t.dim);
                }
            }
        }
    }

    fn heading(ui: &mut egui::Ui, t: &Theme, s: &str) {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(s).size(15.5).color(t.text));
        ui.add_space(2.0);
    }

    fn tokens_menu(ui: &mut egui::Ui, target: &mut String) {
        ui.menu_button("Metadata…", |ui| {
            for (tok, what) in [("*", "Original name"), ("###", "Number (### = 001)"), ("{date}", "Date taken (EXIF), else modified"), ("{time}", "Time taken"), ("{w}", "Width"), ("{h}", "Height"), ("{camera}", "Camera model"), ("{folder}", "Folder name"), ("{ext}", "Original extension")] {
                if ui.button(format!("{}   {}", tok, what)).clicked() {
                    target.push_str(tok);
                    ui.close();
                }
            }
        });
    }

    fn convert_ui(&mut self, ui: &mut egui::Ui, t: &Theme) {
        let cv = &mut self.cv;
        let field_w = (ui.available_width() - 150.0).max(120.0);
        Self::heading(ui, t, "Output");
        ui.radio_value(&mut cv.into_original, true, "Save into the original folder");
        ui.horizontal(|ui| {
            ui.radio_value(&mut cv.into_original, false, "Save into:");
            if ui.add_enabled(!cv.into_original, egui::TextEdit::singleline(&mut cv.into_dir).desired_width(field_w - 44.0).hint_text("a folder")).lost_focus() {
                cv.into_dir = convert::clean_path(&cv.into_dir).to_string();
            }
            if ui.button("…").on_hover_text("Choose a folder").clicked() {
                // start in the typed folder, else in the folder of the first file in the queue
                let typed = PathBuf::from(convert::clean_path(&cv.into_dir));
                let start = if typed.is_dir() { Some(typed) } else { self.queue.first().and_then(|q| q.path.parent().map(|p| p.to_path_buf())) };
                if let Some(d) = crate::platform::folder_dialog(start.as_deref()) {
                    cv.into_dir = d.to_string_lossy().into_owned();
                    cv.into_original = false;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut cv.subfolder_on, "Create subfolder:");
            ui.add_enabled(cv.subfolder_on, egui::TextEdit::singleline(&mut cv.subfolder).desired_width(field_w - 40.0));
        });
        egui::Grid::new("cv_out").num_columns(2).spacing(vec2(10.0, 6.0)).min_col_width(130.0).show(ui, |g| {
            g.label(egui::RichText::new("File name").color(t.dim));
            g.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut cv.name_tpl).desired_width(field_w - 100.0).hint_text("*"));
                Self::tokens_menu(ui, &mut cv.name_tpl);
            });
            g.end_row();
            g.label(egui::RichText::new("If the file exists").color(t.dim));
            egui::ComboBox::from_id_salt("cv_exist").width(field_w - 10.0).selected_text(["Ask", "Skip", "Add a number", "Overwrite"][cv.existing as usize]).show_ui(g, |ui| {
                for (k, s) in ["Ask", "Skip", "Add a number", "Overwrite"].iter().enumerate() {
                    ui.selectable_value(&mut cv.existing, k as u8, *s);
                }
            });
            g.end_row();
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut cv.keep_date, "Keep the modified date");
            ui.checkbox(&mut cv.delete_originals, "Delete originals").on_hover_text("The originals go to the Recycle Bin after a successful conversion");
        });
        Self::heading(ui, t, "Formats");
        let mut fmt_buttons: Vec<Rect> = Vec::new();
        egui::Grid::new("cv_fmt").num_columns(5).spacing(vec2(10.0, 6.0)).show(ui, |g| {
            g.label(egui::RichText::new("Save as").color(t.dim));
            g.label(egui::RichText::new("W").color(t.dim));
            g.label(egui::RichText::new("H").color(t.dim));
            g.label(egui::RichText::new("Aspect").color(t.dim));
            g.label("");
            g.end_row();
            for (k, name) in FORMATS.iter().enumerate() {
                let f = &mut cv.formats[k];
                g.checkbox(&mut f.on, *name);
                g.add(egui::TextEdit::singleline(&mut f.w).desired_width(56.0).hint_text("—"));
                g.add(egui::TextEdit::singleline(&mut f.h).desired_width(56.0).hint_text("—"));
                g.checkbox(&mut f.keep_aspect, "").on_hover_text("Keep the proportions (the picture fits into W × H)");
                // the settings of the format in a panel at the button (as in Affinity); drawn after the table
                let btn = g.add(egui::Button::new("…").selected(self.fmt_open.map(|f| f.0) == Some(k))).on_hover_text("Settings of this format");
                fmt_buttons.push(btn.rect);
                if btn.clicked() {
                    self.fmt_open = if self.fmt_open.map(|f| f.0) == Some(k) { None } else { Some((k, btn.rect.right_bottom())) };
                }
                g.end_row();
            }
        });
        // the panel of the open "…": its own layer (a list opened inside it must not close it); a click
        // outside of it, or Esc, closes it
        if let Some((k, at)) = self.fmt_open {
            let ctx = ui.ctx().clone();
            let area = egui::Area::new(egui::Id::unique("fmt_panel")).order(egui::Order::Foreground).fixed_pos(pos2(at.x - 320.0, at.y + 4.0)).show(&ctx, |ui| {
                egui::Frame::popup(ui.style()).fill(t.panel).stroke(Stroke::new(1.0, t.line)).inner_margin(12.0).show(ui, |ui| {
                    ui.set_min_width(300.0);
                    ui.label(egui::RichText::new(format!("{} settings", FORMATS[k])).size(14.0).color(t.text));
                    ui.add_space(6.0);
                    let label = |g: &mut egui::Ui, s: &str| {
                        g.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| u.label(egui::RichText::new(s).color(t.dim)));
                    };
                    let combo = |g: &mut egui::Ui, id: (&str, usize), v: &mut u8, items: &[&str]| {
                        egui::ComboBox::from_id_salt(id).width(180.0).selected_text(items[(*v as usize).min(items.len() - 1)]).show_ui(g, |u| {
                            for (k, s) in items.iter().enumerate() {
                                u.selectable_value(v, k as u8, *s);
                            }
                        });
                    };
                    egui::Grid::new(("fmt_set", k)).num_columns(2).spacing(vec2(12.0, 10.0)).min_col_width(100.0).show(ui, |g| {
                        match k {
                            0 => {
                                label(g, "Quality:");
                                g.add(egui::Slider::new(&mut cv.jpeg_quality, 50..=100));
                                g.end_row();
                                label(g, "Colour sampling:");
                                let mut c = cv.jpeg_444 as u8;
                                combo(g, ("jpg_sub", k), &mut c, &["4:2:0 (smaller file)", "4:4:4 (sharper colours)"]);
                                cv.jpeg_444 = c == 1;
                                g.end_row();
                                label(g, "");
                                g.checkbox(&mut cv.jpeg_optimize, "Optimize Huffman tables");
                                g.end_row();
                                label(g, "Matte:");
                                let mut m = cv.jpeg_matte_black as u8;
                                combo(g, ("jpg_matte", k), &mut m, &["White", "Black"]);
                                cv.jpeg_matte_black = m == 1;
                                g.end_row();
                            }
                            1 => {
                                label(g, "Compression:");
                                combo(g, ("png_level", k), &mut cv.png_level, &["Fast", "Normal", "Best"]);
                                g.end_row();
                            }
                            2 => {
                                label(g, "Palette:");
                                combo(g, ("gif_pal", k), &mut cv.gif_palette, &convert::GIF_PALETTES);
                                g.end_row();
                                label(g, "Colours:");
                                let names: Vec<String> = convert::GIF_COLOURS.iter().map(|n| n.to_string()).collect();
                                let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
                                let free = cv.gif_palette == 0 || cv.gif_palette == 2;
                                g.add_enabled_ui(free, |u| combo(u, ("gif_n", k), &mut cv.gif_colours, &refs));
                                g.end_row();
                                label(g, "Dithering:");
                                combo(g, ("gif_dither", k), &mut cv.gif_dither, &convert::GIF_DITHER);
                                g.end_row();
                                label(g, "Matte:");
                                let mut m = cv.gif_matte_black as u8;
                                combo(g, ("gif_matte", k), &mut m, &["White", "Black"]);
                                cv.gif_matte_black = m == 1;
                                g.end_row();
                            }
                            3 => {
                                label(g, "Pixels:");
                                g.label(egui::RichText::new("24-bit, 32-bit with transparency").color(t.text));
                                g.end_row();
                            }
                            4 => {
                                label(g, "Compression:");
                                let mut r = cv.tga_rle as u8;
                                combo(g, ("tga_rle", k), &mut r, &["None", "RLE"]);
                                cv.tga_rle = r == 1;
                                g.end_row();
                                label(g, "Orientation:");
                                let mut b = cv.tga_bottom_up as u8;
                                combo(g, ("tga_orient", k), &mut b, &["Top-down", "Bottom-up"]);
                                cv.tga_bottom_up = b == 1;
                                g.end_row();
                            }
                            _ => {
                                label(g, "Compression:");
                                combo(g, ("dds_kind", k), &mut cv.dds_kind, &convert::DDS_KINDS);
                                g.end_row();
                                label(g, "");
                                g.checkbox(&mut cv.dds_mips, "Mipmaps");
                                g.end_row();
                            }
                        }
                        label(g, "Resample:");
                        combo(g, ("resample", k), &mut cv.formats[k].resample, &convert::RESAMPLE);
                        g.end_row();
                    });
                });
            });
            let panel = area.response.rect;
            let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().map(|p| !panel.contains(p) && !fmt_buttons.iter().any(|b| b.contains(p))).unwrap_or(false));
            // a click into the list of a drop-down (open now or in the last frame) is not outside
            let list_open = egui::Popup::is_any_open(&ctx);
            if (outside && !list_open && !self.list_was_open) || ctx.input(|i| i.key_pressed(Key::Escape)) {
                self.fmt_open = None;
            }
            self.list_was_open = list_open;
        }
        ui.checkbox(&mut cv.shrink_only, "Only shrink (smaller pictures keep their size)");
        Self::heading(ui, t, "Operations");
        let half = ((ui.available_width() - 12.0) / 2.0).max(120.0);
        let list = |ui: &mut egui::Ui, id: &str, items: &[Op], sel: &mut Option<usize>| -> Option<usize> {
            let mut dbl = None;
            egui::Frame::new().fill(t.bg).corner_radius(3).inner_margin(4.0).show(ui, |ui| {
                ui.set_width(half - 8.0);
                ui.set_min_height(9.0 * 22.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                for (k, op) in items.iter().enumerate() {
                    let r = ui.selectable_label(*sel == Some(k), op.name());
                    if r.clicked() {
                        *sel = Some(k);
                    }
                    if r.double_clicked() {
                        dbl = Some(k);
                    }
                }
                let _ = id;
            });
            dbl
        };
        let avail: Vec<Op> = OPS.iter().copied().filter(|o| !cv.ops.contains(o)).collect();
        let mut add = None;
        let mut remove = None;
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.label(egui::RichText::new("Available").color(t.dim));
                if let Some(k) = list(ui, "avail", &avail, &mut self.avail_sel) {
                    add = Some(k);
                }
                if ui.add_sized(vec2(half, 24.0), egui::Button::new("Add")).clicked() {
                    add = self.avail_sel;
                }
            });
            ui.vertical(|ui| {
                ui.label(egui::RichText::new("Applied (from the top)").color(t.dim));
                let ops = cv.ops.clone();
                if let Some(k) = list(ui, "applied", &ops, &mut self.applied_sel) {
                    remove = Some(k);
                }
                ui.horizontal(|ui| {
                    let bw = (half - 2.0 * 34.0 - 16.0).max(60.0);
                    if ui.add_sized(vec2(bw, 24.0), egui::Button::new("Remove")).clicked() {
                        remove = self.applied_sel;
                    }
                    if let Some(k) = self.applied_sel {
                        if arrow_button(ui, true, t).clicked() && k > 0 {
                            cv.ops.swap(k, k - 1);
                            self.applied_sel = Some(k - 1);
                        }
                        if arrow_button(ui, false, t).clicked() && k + 1 < cv.ops.len() {
                            cv.ops.swap(k, k + 1);
                            self.applied_sel = Some(k + 1);
                        }
                    }
                });
            });
        });
        if let Some(k) = add.filter(|&k| k < avail.len()) {
            cv.ops.push(avail[k]);
            self.avail_sel = None;
        }
        if let Some(k) = remove.filter(|&k| k < cv.ops.len()) {
            cv.ops.remove(k);
            self.applied_sel = None;
        }
        ui.add_space(6.0);
        ui.checkbox(&mut cv.parallel, "Parallel processing");
    }

    fn rename_ui(&mut self, ui: &mut egui::Ui, t: &Theme) {
        let rn = &mut self.rn;
        let field_w = (ui.available_width() - 150.0).max(120.0);
        Self::heading(ui, t, "Output");
        ui.radio_value(&mut rn.copy, false, "Rename the originals");
        ui.horizontal(|ui| {
            ui.radio_value(&mut rn.copy, true, "Copy into:");
            if ui.add_enabled(rn.copy, egui::TextEdit::singleline(&mut rn.copy_dir).desired_width(field_w - 30.0).hint_text("a folder")).lost_focus() {
                rn.copy_dir = convert::clean_path(&rn.copy_dir).to_string();
            }
            if ui.button("…").on_hover_text("Choose a folder").clicked() {
                let typed = PathBuf::from(convert::clean_path(&rn.copy_dir));
                let start = if typed.is_dir() { Some(typed) } else { self.queue.first().and_then(|q| q.path.parent().map(|p| p.to_path_buf())) };
                if let Some(d) = crate::platform::folder_dialog(start.as_deref()) {
                    rn.copy_dir = d.to_string_lossy().into_owned();
                    rn.copy = true;
                }
            }
        });
        if rn.copy {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("If the file exists").color(t.dim));
                egui::ComboBox::from_id_salt("rn_exist").width(field_w - 30.0).selected_text(["Ask", "Skip", "Add a number", "Overwrite"][rn.existing.min(3) as usize]).show_ui(ui, |ui| {
                    for (k, s) in ["Ask", "Skip", "Add a number", "Overwrite"].iter().enumerate() {
                        ui.selectable_value(&mut rn.existing, k as u8, *s);
                    }
                });
            });
        }
        ui.add_space(6.0);
        ui.horizontal_top(|ui| {
            // steps
            ui.vertical(|ui| {
                ui.label(egui::RichText::new("Steps").size(15.5).color(t.text));
                egui::Frame::new().fill(t.bg).corner_radius(3).inner_margin(4.0).show(ui, |ui| {
                    ui.set_width(170.0);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for k in 0..6 {
                        let s = rn.order[k];
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut rn.on[s], "");
                            if ui.selectable_label(self.rn_step == k, STEP_NAMES[s]).clicked() {
                                self.rn_step = k;
                            }
                        });
                    }
                });
                ui.horizontal(|ui| {
                    let k = self.rn_step;
                    if arrow_button(ui, true, t).on_hover_text("Earlier").clicked() && k > 0 {
                        rn.order.swap(k, k - 1);
                        self.rn_step = k - 1;
                    }
                    if arrow_button(ui, false, t).on_hover_text("Later").clicked() && k < 5 {
                        rn.order.swap(k, k + 1);
                        self.rn_step = k + 1;
                    }
                });
            });
            ui.add_space(10.0);
            // settings of the step
            ui.vertical(|ui| {
                let s = rn.order[self.rn_step];
                ui.label(egui::RichText::new(STEP_NAMES[s]).size(15.5).color(t.text));
                let w = (ui.available_width() - 10.0).max(150.0);
                match s {
                    0 => {
                        ui.add(egui::TextEdit::singleline(&mut rn.template).desired_width(w));
                        Self::tokens_menu(ui, &mut rn.template);
                        ui.radio_value(&mut rn.letters, false, "Numbers for #");
                        ui.radio_value(&mut rn.letters, true, "Letters for #");
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("Start at").color(t.dim));
                            ui.add(egui::DragValue::new(&mut rn.start).range(-999_999..=999_999));
                            ui.label(egui::RichText::new("step").color(t.dim));
                            ui.add(egui::DragValue::new(&mut rn.step).range(-1000..=1000));
                        });
                    }
                    1 => {
                        ui.label(egui::RichText::new("Search for").color(t.dim));
                        ui.add(egui::TextEdit::singleline(&mut rn.find).desired_width(w));
                        ui.label(egui::RichText::new("Replace with").color(t.dim));
                        ui.add(egui::TextEdit::singleline(&mut rn.replace).desired_width(w));
                        Self::tokens_menu(ui, &mut rn.replace);
                        ui.checkbox(&mut rn.case_sensitive, "Case sensitive");
                        ui.checkbox(&mut rn.include_ext, "Include the extension");
                    }
                    2 => {
                        ui.label(egui::RichText::new("Name").color(t.dim));
                        for (v, l) in ["No change", "lowercase", "UPPERCASE", "Title Case"].iter().enumerate() {
                            ui.radio_value(&mut rn.case_name, v as u8, *l);
                        }
                        ui.label(egui::RichText::new("Extension").color(t.dim));
                        for (v, l) in ["No change", "lowercase", "UPPERCASE"].iter().enumerate() {
                            ui.radio_value(&mut rn.case_ext, v as u8, *l);
                        }
                    }
                    3 => {
                        ui.label(egui::RichText::new("Text").color(t.dim));
                        ui.add(egui::TextEdit::singleline(&mut rn.insert).desired_width(w));
                        Self::tokens_menu(ui, &mut rn.insert);
                        ui.radio_value(&mut rn.insert_pos, 0, "At the start");
                        ui.radio_value(&mut rn.insert_pos, 1, "At the end");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut rn.insert_pos, 2, "After");
                            ui.add(egui::DragValue::new(&mut rn.insert_at).range(0..=255));
                            ui.label("characters");
                        });
                    }
                    4 => {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("Remove").color(t.dim));
                            ui.add(egui::DragValue::new(&mut rn.remove_count).range(0..=255));
                            ui.label("characters");
                        });
                        ui.radio_value(&mut rn.remove_pos, 0, "From the start");
                        ui.radio_value(&mut rn.remove_pos, 1, "From the end");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut rn.remove_pos, 2, "After");
                            ui.add(egui::DragValue::new(&mut rn.remove_at).range(0..=255));
                            ui.label("characters");
                        });
                    }
                    _ => {
                        ui.radio_value(&mut rn.strip_mode, 0, "Remove all spaces");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut rn.strip_mode, 1, "Replace with");
                            ui.add(egui::TextEdit::singleline(&mut rn.strip_with).desired_width(50.0));
                        });
                        ui.radio_value(&mut rn.strip_mode, 2, "Only at the start and end");
                    }
                }
            });
        });
        Self::heading(ui, t, "After renaming");
        ui.checkbox(&mut rn.remove_done, if rn.copy { "Remove copied files from the queue" } else { "Remove renamed files from the queue" });
    }
}

/// A small button with a triangle up or down (the fonts have no arrow glyphs).
fn arrow_button(ui: &mut egui::Ui, up: bool, t: &Theme) -> egui::Response {
    let r = ui.add_sized(vec2(36.0, 24.0), egui::Button::new(""));
    let c = r.rect.center();
    let (a, b) = if up { (-3.0, 3.0) } else { (3.0, -3.0) };
    let col = if r.enabled() { t.text } else { t.dim };
    ui.painter().add(egui::Shape::convex_polygon(vec![pos2(c.x, c.y + a), pos2(c.x + 5.0, c.y + b), pos2(c.x - 5.0, c.y + b)], col, Stroke::NONE));
    r
}

/// Date, time, size and camera of a picture, from its headers (EXIF "Taken" is "DD.MM.YYYY HH:MM:SS").
fn read_meta(p: &Path) -> Meta {
    let q = crate::loader::quick_info(p);
    let mut m = Meta { size: q.size, ..Default::default() };
    for (k, v) in &q.exif {
        match k.as_str() {
            "Taken" if v.len() >= 19 && v.is_char_boundary(10) && v.is_char_boundary(19) => {
                let (d, tm) = (&v[..10], &v[11..19]);
                let parts: Vec<&str> = d.split('.').collect();
                if parts.len() == 3 {
                    m.date = Some(format!("{}-{}-{}", parts[2], parts[1], parts[0]));
                    m.time = Some(tm.replace(':', "-"));
                }
            }
            "Camera" => m.camera = Some(v.trim().to_string()),
            _ => {}
        }
    }
    if let Some(t) = q.modified.and_then(crate::platform::local_time) {
        m.mdate = Some((format!("{:04}-{:02}-{:02}", t.0, t.1, t.2), format!("{:02}-{:02}-{:02}", t.3, t.4, t.5)));
    }
    m
}
