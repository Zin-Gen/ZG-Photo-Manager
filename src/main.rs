// ZG Photo Manager — a fast, free picture viewer. GPL-3.0-or-later.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod app;
mod batch;
mod cachewin;
mod config;
mod decode;
mod fileops;
mod rename;
mod convert;
mod dialog;
mod dups;
mod dupsui;
mod icons;
mod lnk;
mod loader;
mod manage;
mod platform;
mod thumbs;

use eframe::egui;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn main() -> eframe::Result<()> {
    // a full path (a relative one would mean something else to an already running window), and then the working
    // folder moved to the program's own: a process holds its working folder, which then cannot be renamed or
    // deleted (Explorer starts us in the folder of the picture)
    let arg: Option<PathBuf> = std::env::args_os().nth(1).map(|a| app::full_path(&PathBuf::from(a)));
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
        let _ = std::env::set_current_dir(d);
    }
    let mon = platform::monitor_of_foreground();

    // single instance: hand the file to the running viewer and quit
    if !platform::claim_first() && platform::send_to_running(arg.as_deref().unwrap_or(std::path::Path::new("")), mon) {
        return Ok(());
    }
    let repaint: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));
    let (tx, rx) = std::sync::mpsc::channel();
    {
        let repaint = repaint.clone();
        platform::serve(move |p, m| {
            let _ = tx.send((p, m));
            if let Some(c) = repaint.lock().unwrap().as_ref() {
                c.request_repaint();
            }
        });
    }

    let st = config::Settings::load();
    decode::COLOR_MANAGE.store(st.color, std::sync::atomic::Ordering::Relaxed);
    thumbs::CACHE_MB.store(st.cache_mb, std::sync::atomic::Ordering::Relaxed);
    // start decoding the first picture right away, while the window and OpenGL start up
    let loader = loader::Loader::new(2, repaint.clone());
    if let Some(p) = arg.as_ref().map(|p| app::full_path(&app::resolve_link(p.clone()))).filter(|p| p.is_file()) {
        loader.want(vec![p], Default::default());
    }

    let mut vp = egui::ViewportBuilder::default().with_title(app::APP_NAME).with_min_inner_size([320.0, 240.0]).with_maximized(true).with_drag_and_drop(true);
    match (mon, st.restored) {
        (Some(m), _) => {
            // open on the monitor of the window the file was opened from (restored size from the last time)
            let s = m.scale.max(0.5);
            let (w, h) = st.restored.map(|r| (r[2], r[3])).unwrap_or((m.w as f32 / s * 0.7, m.h as f32 / s * 0.7));
            let (w, h) = (w.min(m.w as f32 / s), h.min(m.h as f32 / s));
            vp = vp.with_inner_size([w, h]).with_position([m.x as f32 / s + (m.w as f32 / s - w) / 2.0, m.y as f32 / s + (m.h as f32 / s - h) / 2.0]);
        }
        (None, Some(r)) => vp = vp.with_inner_size([r[2], r[3]]).with_position([r[0], r[1]]),
        _ => vp = vp.with_inner_size([1280.0, 800.0]),
    }
    let opts = eframe::NativeOptions { viewport: vp, renderer: eframe::Renderer::Glow, ..Default::default() };
    eframe::run_native(
        app::APP_NAME,
        opts,
        Box::new(move |cc| {
            *repaint.lock().unwrap() = Some(cc.egui_ctx.clone());
            #[cfg(windows)]
            cc.egui_ctx.add_plugin(platform::ClipPlugin::default());
            Ok(Box::new(app::ImgApp::new(cc, st, loader, arg, rx, repaint.clone())))
        }),
    )
}
