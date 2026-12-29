// "Thumbnail cache" window: summary, folders that have cached thumbnails (missing folders marked), and removing
// the thumbnails of a folder, of pictures that no longer exist, or all of them.
use crate::config::Theme;
use crate::thumbs;
use eframe::egui::{self, pos2, vec2, Color32, CornerRadius, FontId, Rect, Sense, Stroke};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

#[derive(Default, Clone, Copy)]
struct Agg {
    count: u64,
    bytes: u64,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Ok,
    Missing,
    /// on a drive that is not connected now
    Offline,
}

pub struct Summary {
    total: Agg,
    unknown: Agg,
    orphans: Agg,
    offline: Agg,
    folders: usize,
    nodes: BTreeMap<PathBuf, (Agg, State)>, // folder → (totals incl. subfolders, state)
    children: BTreeMap<PathBuf, Vec<PathBuf>>,
    roots: Vec<PathBuf>,
    /// folders that hold thumbnails themselves (not only in subfolders)
    direct: HashSet<PathBuf>,
}

fn summarize(entries: Vec<thumbs::Entry>) -> Summary {
    let mut s = Summary { total: Agg::default(), unknown: Agg::default(), orphans: Agg::default(), offline: Agg::default(), folders: 0, nodes: BTreeMap::new(), children: BTreeMap::new(), roots: Vec::new(), direct: HashSet::new() };
    let mut direct: BTreeMap<PathBuf, Agg> = BTreeMap::new();
    let mut off = thumbs::Offline::default();
    for e in &entries {
        s.total.count += 1;
        s.total.bytes += e.bytes;
        match e.source.as_ref().and_then(|p| p.parent().map(|d| (p, d.to_path_buf()))) {
            Some((src, d)) => {
                let a = direct.entry(d).or_default();
                a.count += 1;
                a.bytes += e.bytes;
                if off.check(src) {
                    s.offline.count += 1;
                    s.offline.bytes += e.bytes;
                } else if !src.is_file() {
                    s.orphans.count += 1;
                    s.orphans.bytes += e.bytes;
                }
            }
            None => {
                s.unknown.count += 1;
                s.unknown.bytes += e.bytes;
            }
        }
    }
    s.folders = direct.len();
    s.direct = direct.keys().cloned().collect();
    for (d, a) in &direct {
        let mut cur: Option<&Path> = Some(d.as_path());
        let mut child: Option<PathBuf> = None;
        while let Some(c) = cur {
            if !s.nodes.contains_key(c) {
                let st = if off.check(c) {
                    State::Offline
                } else if c.is_dir() {
                    State::Ok
                } else {
                    State::Missing
                };
                s.nodes.insert(c.to_path_buf(), (Agg::default(), st));
            }
            let n = s.nodes.get_mut(c).unwrap();
            n.0.count += a.count;
            n.0.bytes += a.bytes;
            if let Some(ch) = child.take() {
                let v = s.children.entry(c.to_path_buf()).or_default();
                if !v.contains(&ch) {
                    v.push(ch);
                }
            }
            child = Some(c.to_path_buf());
            cur = c.parent();
            if cur.is_none() {
                let r = c.to_path_buf();
                if !s.roots.contains(&r) {
                    s.roots.push(r);
                }
            }
        }
    }
    for v in s.children.values_mut() {
        v.sort_by(|a, b| crate::app::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    }
    s
}

pub struct CacheWin {
    rx: Option<Receiver<Summary>>,
    sum: Option<Summary>,
    expanded: HashSet<PathBuf>,
    selected: Option<PathBuf>,
}

fn size_text(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.2} GB", b as f64 / (1u64 << 30) as f64)
    } else if b >= 1 << 20 {
        format!("{:.1} MB", b as f64 / (1u64 << 20) as f64)
    } else {
        format!("{:.0} KB", b as f64 / 1024.0)
    }
}

impl CacheWin {
    pub fn new(ctx: &egui::Context) -> CacheWin {
        let mut w = CacheWin { rx: None, sum: None, expanded: HashSet::new(), selected: None };
        w.rescan(ctx, None::<fn()>);
        w
    }

    /// Runs `job` (if any) and then scans the cache again, on a worker thread.
    fn rescan(&mut self, ctx: &egui::Context, job: Option<impl FnOnce() + Send + 'static>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let c = ctx.clone();
        std::thread::spawn(move || {
            if let Some(j) = job {
                j();
            }
            let _ = tx.send(summarize(thumbs::scan()));
            c.request_repaint();
        });
        self.rx = Some(rx);
    }

    /// Draws the window; returns false when it is closed.
    pub fn ui(&mut self, ctx: &egui::Context, t: &Theme, accent: Color32) -> bool {
        if let Some(rx) = &self.rx {
            if let Ok(s) = rx.try_recv() {
                if self.expanded.is_empty() {
                    // the first level is open
                    for r in &s.roots {
                        let mut c = r.clone();
                        while !s.direct.contains(&c) {
                            match s.children.get(&c) {
                                Some(v) if v.len() == 1 => c = v[0].clone(),
                                _ => break,
                            }
                        }
                        self.expanded.insert(c);
                    }
                }
                self.sum = Some(s);
                self.rx = None;
            }
        }
        let mut open = true;
        let screen = ctx.content_rect();
        let size = vec2(760.0, 500.0).min(screen.size() - vec2(40.0, 40.0)).max(vec2(460.0, 280.0));
        let r = Rect::from_center_size(screen.center(), size);
        let mut job: Option<Box<dyn FnOnce() + Send>> = None;
        egui::Area::new(egui::Id::unique("cachewin")).order(egui::Order::Foreground).constrain(false).fixed_pos(screen.min).show(ctx, |ui| {
            ui.set_min_size(screen.size());
            let bg = ui.allocate_rect(screen, Sense::click());
            ui.painter().rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(90));
            if bg.clicked() && !bg.interact_pointer_pos().map(|p| r.contains(p)).unwrap_or(false) {
                open = false;
            }
            let _ = ui.allocate_rect(r, Sense::click());
            ui.painter().rect_filled(r, CornerRadius::same(6), t.panel);
            let side = Rect::from_min_size(r.min, vec2(200.0, size.y));
            ui.painter().rect_filled(side, CornerRadius { nw: 6, sw: 6, ne: 0, se: 0 }, t.bar);
            // summary
            let p = ui.painter();
            let mut y = side.top() + 20.0;
            p.text(pos2(side.left() + 16.0, y), egui::Align2::LEFT_CENTER, "Thumbnail cache", FontId::proportional(15.0), t.text);
            y += 30.0;
            let rows: Vec<(&str, String)> = match &self.sum {
                None => vec![("", "Reading…".to_string())],
                Some(s) => vec![
                    ("Thumbnails", s.total.count.to_string()),
                    ("Folders", s.folders.to_string()),
                    ("Size", size_text(s.total.bytes)),
                    ("Orphans", format!("{} ({})", s.orphans.count + s.unknown.count, size_text(s.orphans.bytes + s.unknown.bytes))),
                    ("Offline", format!("{} ({})", s.offline.count, size_text(s.offline.bytes))),
                ],
            };
            for (k, v) in rows {
                p.text(pos2(side.left() + 16.0, y), egui::Align2::LEFT_CENTER, k, FontId::proportional(12.5), t.dim);
                p.text(pos2(side.left() + 96.0, y), egui::Align2::LEFT_CENTER, v, FontId::proportional(12.5), t.text);
                y += 22.0;
            }
            y += 10.0;
            p.text(pos2(side.left() + 16.0, y), egui::Align2::LEFT_CENTER, "Orphans: pictures that were", FontId::proportional(11.5), t.dim);
            p.text(pos2(side.left() + 16.0, y + 15.0), egui::Align2::LEFT_CENTER, "moved, renamed or deleted.", FontId::proportional(11.5), t.dim);
            p.text(pos2(side.left() + 16.0, y + 38.0), egui::Align2::LEFT_CENTER, "Offline: drives that are not", FontId::proportional(11.5), t.dim);
            p.text(pos2(side.left() + 16.0, y + 53.0), egui::Align2::LEFT_CENTER, "connected now. Kept by", FontId::proportional(11.5), t.dim);
            p.text(pos2(side.left() + 16.0, y + 68.0), egui::Align2::LEFT_CENTER, "Remove orphans.", FontId::proportional(11.5), t.dim);

            // folder tree
            let tree = Rect::from_min_max(pos2(side.right() + 16.0, r.top() + 16.0), pos2(r.right() - 16.0, r.bottom() - 56.0));
            let mut cu = ui.new_child(egui::UiBuilder::new().max_rect(tree).layout(egui::Layout::top_down(egui::Align::Min)));
            cu.set_clip_rect(tree);
            let mut toggle: Option<PathBuf> = None;
            let mut select: Option<PathBuf> = None;
            if let Some(s) = &self.sum {
                if s.nodes.is_empty() {
                    cu.label(egui::RichText::new("The cache is empty.").color(t.dim));
                }
                let mut list: Vec<(usize, PathBuf, String)> = Vec::new();
                fn walk(s: &Summary, exp: &HashSet<PathBuf>, p: &Path, d: usize, out: &mut Vec<(usize, PathBuf, String)>) {
                    // a chain of folders with a single subfolder and no thumbnails of their own is one row
                    let mut p = p.to_path_buf();
                    let mut label = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.to_string_lossy().to_string());
                    while !s.direct.contains(&p) {
                        match s.children.get(&p) {
                            Some(v) if v.len() == 1 => {
                                p = v[0].clone();
                                let n = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                                if !label.ends_with(std::path::MAIN_SEPARATOR) {
                                    label.push(std::path::MAIN_SEPARATOR);
                                }
                                label += &n;
                            }
                            _ => break,
                        }
                    }
                    out.push((d, p.clone(), label));
                    let p = p.as_path();
                    if exp.contains(p) {
                        if let Some(ch) = s.children.get(p) {
                            for c in ch {
                                walk(s, exp, c, d + 1, out);
                            }
                        }
                    }
                }
                for root in &s.roots {
                    walk(s, &self.expanded, root, 0, &mut list);
                }
                egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("cache_tree").show(&mut cu, |ui| {
                    for (d, path, name) in list {
                        let (agg, state) = s.nodes.get(&path).copied().unwrap_or((Agg::default(), State::Ok));
                        let (row, resp) = ui.allocate_exact_size(vec2(tree.width(), 22.0), Sense::click());
                        if self.selected.as_ref() == Some(&path) {
                            ui.painter().rect_filled(row, CornerRadius::ZERO, accent.gamma_multiply(0.35));
                        } else if resp.hovered() {
                            ui.painter().rect_filled(row, CornerRadius::ZERO, t.hover);
                        }
                        let x0 = row.left() + 6.0 + d as f32 * 14.0;
                        let has_kids = s.children.get(&path).map(|v| !v.is_empty()).unwrap_or(false);
                        if has_kids {
                            let c = pos2(x0 + 6.0, row.center().y);
                            let st = Stroke::new(1.0, t.dim);
                            if self.expanded.contains(&path) {
                                ui.painter().line_segment([pos2(c.x - 3.5, c.y - 1.5), pos2(c.x, c.y + 2.0)], st);
                                ui.painter().line_segment([pos2(c.x, c.y + 2.0), pos2(c.x + 3.5, c.y - 1.5)], st);
                            } else {
                                ui.painter().line_segment([pos2(c.x - 1.5, c.y - 3.5), pos2(c.x + 2.0, c.y)], st);
                                ui.painter().line_segment([pos2(c.x + 2.0, c.y), pos2(c.x - 1.5, c.y + 3.5)], st);
                            }
                        }
                        let label = match state {
                            State::Ok => name,
                            State::Missing => format!("{}  (missing)", name),
                            State::Offline => format!("{}  (offline)", name),
                        };
                        ui.painter().text(pos2(x0 + 16.0, row.center().y), egui::Align2::LEFT_CENTER, label, FontId::proportional(13.0), if state == State::Ok { t.text } else { t.dim });
                        ui.painter().text(pos2(row.right() - 12.0, row.center().y), egui::Align2::RIGHT_CENTER, format!("{}   {}", agg.count, size_text(agg.bytes)), FontId::proportional(12.0), t.dim);
                        if resp.clicked() {
                            if has_kids && resp.interact_pointer_pos().map(|q| q.x < x0 + 14.0).unwrap_or(false) {
                                toggle = Some(path.clone());
                            } else {
                                select = Some(path.clone());
                            }
                        }
                        if resp.double_clicked() && has_kids {
                            toggle = Some(path.clone());
                        }
                    }
                });
            } else {
                cu.label(egui::RichText::new("Reading the cache…").color(t.dim));
            }
            if let Some(p) = toggle {
                if !self.expanded.remove(&p) {
                    self.expanded.insert(p);
                }
            }
            if let Some(p) = select {
                self.selected = Some(p);
            }
            // buttons
            let br = Rect::from_min_max(pos2(side.right() + 16.0, r.bottom() - 44.0), pos2(r.right() - 16.0, r.bottom() - 14.0));
            let mut bu = ui.new_child(egui::UiBuilder::new().max_rect(br).layout(egui::Layout::left_to_right(egui::Align::Center)));
            let busy = self.rx.is_some();
            if bu.add_enabled(self.selected.is_some() && !busy, egui::Button::new("  Remove thumbnails  ")).on_hover_text("Selected folder and its subfolders").clicked() {
                let d = self.selected.clone().unwrap();
                job = Some(Box::new(move || {
                    thumbs::remove_folder(&d);
                }));
                self.selected = None;
            }
            if bu.add_enabled(!busy, egui::Button::new("  Remove orphans  ")).clicked() {
                job = Some(Box::new(thumbs::remove_orphans));
            }
            if bu.add_enabled(!busy, egui::Button::new("  Clear all  ")).clicked() {
                job = Some(Box::new(thumbs::clear));
            }
            bu.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                if u.button("  Close  ").clicked() {
                    open = false;
                }
            });
        });
        if let Some(j) = job {
            self.rescan(ctx, Some(j));
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            open = false;
        }
        open
    }
}
