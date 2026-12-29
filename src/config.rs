// Settings (ini file next to the exe) and colour themes.
use eframe::egui::Color32;
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq)]
pub enum Wheel {
    Browse, // wheel = next / previous picture, Ctrl + wheel = zoom
    Zoom,   // wheel = zoom, Ctrl + wheel = next / previous picture
}

#[derive(Clone)]
pub struct Settings {
    pub theme: usize,
    pub accent: usize,
    pub wheel: Wheel,
    pub preload: bool,
    pub color: bool,
    pub info: bool,
    pub last_dir: Option<std::path::PathBuf>,
    pub thumb: f32,
    /// Manage view: 0 thumbnails, 1 details, 2 tiles, 3 filmstrip
    pub mview: u8,
    pub tile: f32,
    pub film: f32,
    pub dsize: f32,
    pub cols: [f32; 5],
    /// sort column and descending
    pub sort: (usize, bool),
    pub cache_mb: u64,
    pub info_w: f32,
    pub tree_w: f32,
    /// Batch: width of the folder and of the settings panel
    pub batch_w: f32,
    pub batch_set_w: f32,
    /// Column edges of the Batch queue (shares of its width).
    pub queue_cols: [f32; 3],
    /// Duplicates: sensitivity, aspect tolerance, graphics card, parallel pictures (0 = all cores), width of the
    /// folders and of the settings
    pub dups: [f32; 6],
    /// Restored (not maximized) window rectangle in points: x, y, w, h.
    pub restored: Option<[f32; 4]>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { theme: 0, accent: 0, wheel: Wheel::Browse, preload: true, color: true, info: false, last_dir: None, thumb: 160.0, mview: 0, tile: 96.0, film: 112.0, dsize: 24.0, cols: crate::manage::COLUMN_W, sort: (0, false), cache_mb: 1024, info_w: 320.0, tree_w: 240.0, batch_w: 520.0, batch_set_w: 480.0, queue_cols: [0.34, 0.58, 0.84], dups: DUPS, restored: None }
    }
}

const DUPS: [f32; 6] = [6.0, 3.0, 1.0, 0.0, 260.0, 320.0];

/// A number from the ini file; anything that is not a finite number (also "nan", "inf") gives the default.
fn num(v: &str, def: f32) -> f32 {
    v.parse::<f32>().ok().filter(|x| x.is_finite()).unwrap_or(def)
}

pub fn ini_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.with_file_name("zgphotomanager.ini")
}

impl Settings {
    pub fn load() -> Settings {
        let mut s = Settings::default();
        // versions up to 0.9.3 kept the settings in vibeviewer.ini (the program's old name)
        let ini = ini_path();
        let Ok(text) = std::fs::read_to_string(&ini).or_else(|_| std::fs::read_to_string(ini.with_file_name("vibeviewer.ini"))) else { return s };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "theme" => s.theme = v.parse().unwrap_or(0).min(THEMES.len() - 1),
                "accent" => s.accent = v.parse().unwrap_or(0).min(ACCENTS.len() - 1),
                "wheel" => s.wheel = if v == "zoom" { Wheel::Zoom } else { Wheel::Browse },
                "preload" => s.preload = v != "0",
                "color" => s.color = v != "0",
                "info" => s.info = v == "1",
                "last_dir" => s.last_dir = if v.is_empty() { None } else { Some(std::path::PathBuf::from(v)) },
                "tree_w" => s.tree_w = num(v, 240.0).clamp(140.0, 800.0),
                "info_w" => s.info_w = num(v, 320.0).clamp(220.0, 900.0),
                "batch_w" => s.batch_w = num(v, 520.0).clamp(260.0, 1400.0),
                "batch_set_w" => s.batch_set_w = num(v, 480.0).clamp(360.0, 900.0),
                "queue_cols" => {
                    let n: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse::<f32>().ok()).filter(|x| x.is_finite()).collect();
                    if n.len() == 3 && n[0] >= 0.05 && n[0] + 0.05 <= n[1] && n[1] + 0.05 <= n[2] && n[2] <= 0.95 {
                        s.queue_cols = [n[0], n[1], n[2]];
                    }
                }
                "dups" => {
                    let n: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse::<f32>().ok()).filter(|x| x.is_finite()).collect();
                    if n.len() == 6 {
                        let lim = [(0.0, 20.0), (0.0, 20.0), (0.0, 1.0), (0.0, 256.0), (180.0, 900.0), (300.0, 800.0)];
                        for i in 0..6 {
                            s.dups[i] = n[i].clamp(lim[i].0, lim[i].1);
                        }
                    }
                }
                "tile" => s.tile = num(v, 96.0).clamp(48.0, 192.0),
                "film" => s.film = num(v, 112.0).clamp(64.0, 192.0),
                "dsize" => s.dsize = num(v, 24.0).clamp(16.0, 64.0),
                "cols" => {
                    let n: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse::<f32>().ok()).filter(|x| x.is_finite()).collect();
                    if n.len() == 5 {
                        for (i, w) in n.into_iter().enumerate() {
                            s.cols[i] = w.clamp(50.0, 1200.0);
                        }
                    }
                }
                "sort" => {
                    let (c, d) = v.split_once(',').unwrap_or((v, "0"));
                    s.sort = (c.trim().parse().unwrap_or(0usize).min(4), d.trim() == "1");
                }
                "mview" => s.mview = v.parse().unwrap_or(0u8).min(3),
                "cache_mb" => s.cache_mb = v.parse().unwrap_or(1024u64).min(20480),
                "thumb" => s.thumb = num(v, 160.0).clamp(64.0, 256.0),
                "window" => {
                    let n: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse::<f32>().ok()).filter(|x| x.is_finite()).collect();
                    if n.len() == 4 && n[2] > 100.0 && n[3] > 100.0 {
                        s.restored = Some([n[0], n[1], n[2], n[3]]);
                    }
                }
                _ => {}
            }
        }
        s
    }

    pub fn save(&self) {
        let mut t = String::from("[zgphotomanager]\n");
        t += &format!("theme={}\naccent={}\n", self.theme, self.accent);
        t += &format!("wheel={}\n", if self.wheel == Wheel::Zoom { "zoom" } else { "browse" });
        t += &format!("preload={}\ncolor={}\ninfo={}\n", self.preload as u8, self.color as u8, self.info as u8);
        if let Some(d) = &self.last_dir {
            t += &format!("last_dir={}\n", d.to_string_lossy());
        }
        t += &format!("mview={}\ntile={}\nfilm={}\ndsize={}\n", self.mview, self.tile, self.film, self.dsize);
        t += &format!("cols={}\nsort={},{}\n", self.cols.iter().map(|w| w.to_string()).collect::<Vec<_>>().join(","), self.sort.0, self.sort.1 as u8);
        t += &format!("thumb={}\ncache_mb={}\ninfo_w={}\ntree_w={}\n", self.thumb, self.cache_mb, self.info_w, self.tree_w);
        t += &format!("batch_w={}\nbatch_set_w={}\nqueue_cols={},{},{}\n", self.batch_w, self.batch_set_w, self.queue_cols[0], self.queue_cols[1], self.queue_cols[2]);
        t += &format!("dups={}\n", self.dups.iter().map(|w| w.to_string()).collect::<Vec<_>>().join(","));
        if let Some(r) = self.restored {
            t += &format!("window={},{},{},{}\n", r[0], r[1], r[2], r[3]);
        }
        // written under another name first: a crash or power cut while writing never leaves an empty ini
        let p = ini_path();
        let tmp = p.with_extension("ini.tmp");
        if std::fs::write(&tmp, t).is_ok() && std::fs::rename(&tmp, &p).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

pub struct Theme {
    pub name: &'static str,
    pub dark: bool,
    pub bg: Color32,     // around the picture
    pub bar: Color32,    // top bar and status bar
    pub panel: Color32,  // Options window
    pub hover: Color32,  // button hover
    pub text: Color32,
    pub dim: Color32,    // secondary text
    pub icon: Color32,
    pub line: Color32,   // separators
    pub track: Color32,  // menu separator lines (same as VibePlayer)
}

const fn c(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

pub const THEMES: [Theme; 5] = [
    Theme { name: "Dark gray", dark: true, bg: c(30, 30, 30), bar: c(37, 37, 38), panel: c(43, 43, 45), hover: c(58, 58, 61), text: c(225, 225, 225), dim: c(150, 150, 150), icon: c(215, 215, 215), line: c(55, 55, 58), track: c(70, 70, 74) },
    Theme { name: "Dark blue", dark: true, bg: c(15, 19, 24), bar: c(22, 27, 34), panel: c(28, 34, 42), hover: c(42, 50, 61), text: c(222, 228, 235), dim: c(140, 150, 162), icon: c(210, 218, 228), line: c(38, 46, 56), track: c(52, 64, 82) },
    Theme { name: "Light gray", dark: false, bg: c(200, 200, 200), bar: c(214, 214, 214), panel: c(222, 222, 222), hover: c(190, 190, 190), text: c(30, 30, 30), dim: c(90, 90, 90), icon: c(45, 45, 45), line: c(180, 180, 180), track: c(150, 150, 157) },
    Theme { name: "White", dark: false, bg: c(240, 240, 240), bar: c(250, 250, 250), panel: c(255, 255, 255), hover: c(225, 225, 225), text: c(25, 25, 25), dim: c(100, 100, 100), icon: c(40, 40, 40), line: c(215, 215, 215), track: c(190, 190, 196) },
    Theme { name: "Matcha latte", dark: false, bg: c(205, 215, 190), bar: c(218, 226, 204), panel: c(226, 233, 214), hover: c(194, 205, 178), text: c(35, 45, 30), dim: c(90, 105, 80), icon: c(50, 62, 42), line: c(185, 197, 168), track: c(160, 178, 140) },
];

pub const ACCENTS: [(&str, Color32); 4] = [("Blue", c(0, 120, 215)), ("Purple", c(0x70, 0x00, 0x95)), ("Green", c(0x61, 0xC2, 0x50)), ("Orange", c(0xE0, 0x7B, 0x1A))];
