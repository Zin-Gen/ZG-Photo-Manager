// Toolbar icons: thin line shapes on a 16×16 grid, rasterized by own code at an integer multiple of the screen
// scale (1 px lines at 100 %, 2 px at 150–200 %), so they are always sharp. Coordinates are in grid units;
// x.5 is the centre of a pixel.
use eframe::egui::{Color32, ColorImage};

#[derive(Clone, Copy)]
enum P {
    L(f32, f32, f32, f32),           // line
    A(f32, f32, f32, f32, f32),      // arc: centre, radius, start and end angle (degrees, 0 = right, 90 = down)
    D(f32, f32),                     // filled 1×1 cell at its top-left corner
}
use P::*;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Icon {
    Menu,
    Open,
    Prev,
    Next,
    RotLeft,
    RotRight,
    ZoomIn,
    ZoomOut,
    Actual,
    Fit,
    Fullscreen,
    Delete,
    Mips,
    Play,
    Pause,
    StepBack,
    StepFwd,
    Info,
    Up,
    ViewThumbs,
    ViewDetails,
    ViewTiles,
    ViewFilm,
}

pub const ALL: [Icon; 23] = [
    Icon::Menu, Icon::Open, Icon::Prev, Icon::Next, Icon::RotLeft, Icon::RotRight, Icon::ZoomIn, Icon::ZoomOut, Icon::Actual, Icon::Fit, Icon::Fullscreen, Icon::Delete, Icon::Mips, Icon::Play, Icon::Pause, Icon::StepBack, Icon::StepFwd, Icon::Info, Icon::Up, Icon::ViewThumbs, Icon::ViewDetails, Icon::ViewTiles, Icon::ViewFilm,
];

fn rect(v: &mut Vec<P>, x0: f32, y0: f32, x1: f32, y1: f32) {
    v.extend([L(x0, y0, x1, y0), L(x1, y0, x1, y1), L(x1, y1, x0, y1), L(x0, y1, x0, y0)]);
}

fn mirror(v: Vec<P>) -> Vec<P> {
    v.into_iter()
        .map(|p| match p {
            L(a, b, c, d) => L(16.0 - a, b, 16.0 - c, d),
            A(cx, cy, r, a0, a1) => A(16.0 - cx, cy, r, 180.0 - a1, 180.0 - a0),
            D(x, y) => D(15.0 - x, y),
        })
        .collect()
}

fn shapes(i: Icon) -> Vec<P> {
    let mut v = Vec::new();
    match i {
        Icon::Menu => v.extend([L(2.5, 4.5, 13.5, 4.5), L(2.5, 8.5, 13.5, 8.5), L(2.5, 12.5, 13.5, 12.5)]),
        Icon::Open => v.extend([L(8.5, 3.5, 13.5, 9.5), L(13.5, 9.5, 3.5, 9.5), L(3.5, 9.5, 8.5, 3.5), L(3.5, 12.5, 13.5, 12.5)]),
        Icon::Prev => v.extend([L(3.5, 8.5, 13.5, 8.5), L(3.5, 8.5, 8.5, 3.5), L(3.5, 8.5, 8.5, 13.5)]),
        Icon::Next => return mirror(shapes(Icon::Prev)),
        Icon::RotLeft => v.extend([A(8.5, 9.0, 5.0, -90.0, 180.0), L(8.5, 4.0, 10.6, 1.9), L(8.5, 4.0, 10.6, 6.1)]),
        Icon::RotRight => return mirror(shapes(Icon::RotLeft)),
        Icon::ZoomIn | Icon::ZoomOut => {
            v.extend([A(7.5, 7.5, 4.5, 0.0, 360.0), L(10.9, 10.9, 13.6, 13.6), L(5.5, 7.5, 9.5, 7.5)]);
            if i == Icon::ZoomIn {
                v.push(L(7.5, 5.5, 7.5, 9.5));
            }
        }
        Icon::Actual => v.extend([
            L(4.5, 4.5, 4.5, 12.5), D(3.0, 5.0), L(11.5, 4.5, 11.5, 12.5), D(10.0, 5.0),
            D(7.0, 6.0), D(8.0, 6.0), D(7.0, 7.0), D(8.0, 7.0), D(7.0, 10.0), D(8.0, 10.0), D(7.0, 11.0), D(8.0, 11.0),
        ]),
        Icon::Fit => {
            rect(&mut v, 2.5, 3.5, 13.5, 12.5);
            rect(&mut v, 5.5, 6.5, 10.5, 9.5);
        }
        Icon::Fullscreen => v.extend([
            L(2.5, 6.5, 2.5, 2.5), L(2.5, 2.5, 6.5, 2.5), L(9.5, 2.5, 13.5, 2.5), L(13.5, 2.5, 13.5, 6.5),
            L(2.5, 9.5, 2.5, 13.5), L(2.5, 13.5, 6.5, 13.5), L(9.5, 13.5, 13.5, 13.5), L(13.5, 13.5, 13.5, 9.5),
        ]),
        Icon::Delete => v.extend([
            L(2.5, 4.5, 13.5, 4.5), L(6.5, 4.5, 6.5, 2.5), L(6.5, 2.5, 9.5, 2.5), L(9.5, 2.5, 9.5, 4.5),
            L(4.5, 6.5, 4.5, 13.5), L(4.5, 13.5, 11.5, 13.5), L(11.5, 13.5, 11.5, 6.5), L(6.5, 7.5, 6.5, 11.5), L(9.5, 7.5, 9.5, 11.5),
        ]),
        Icon::Mips => {
            rect(&mut v, 1.5, 4.5, 8.5, 11.5);
            rect(&mut v, 10.5, 4.5, 13.5, 7.5);
            rect(&mut v, 10.5, 9.5, 11.5, 10.5);
        }
        Icon::Play => v.extend([L(5.5, 3.5, 5.5, 13.5), L(5.5, 3.5, 12.5, 8.5), L(5.5, 13.5, 12.5, 8.5)]),
        Icon::Pause => v.extend([L(5.5, 3.5, 5.5, 12.5), L(10.5, 3.5, 10.5, 12.5)]),
        // a bar and a triangle pointing at it: one frame back / forward
        Icon::StepBack => v.extend([L(3.5, 3.5, 3.5, 13.5), L(12.5, 3.5, 12.5, 13.5), L(12.5, 3.5, 5.5, 8.5), L(12.5, 13.5, 5.5, 8.5)]),
        Icon::StepFwd => return mirror(shapes(Icon::StepBack)),
        Icon::Up => v.extend([L(8.5, 3.5, 8.5, 13.5), L(8.5, 3.5, 3.5, 8.5), L(8.5, 3.5, 13.5, 8.5)]),
        Icon::ViewThumbs => {
            rect(&mut v, 2.5, 2.5, 6.5, 6.5);
            rect(&mut v, 9.5, 2.5, 13.5, 6.5);
            rect(&mut v, 2.5, 9.5, 6.5, 13.5);
            rect(&mut v, 9.5, 9.5, 13.5, 13.5);
        }
        Icon::ViewDetails => {
            for y in [3.0f32, 6.0, 9.0, 12.0] {
                v.extend([D(2.0, y), D(3.0, y), L(6.5, y + 0.5, 13.5, y + 0.5)]);
            }
        }
        Icon::ViewTiles => {
            rect(&mut v, 2.5, 2.5, 6.5, 6.5);
            rect(&mut v, 2.5, 9.5, 6.5, 13.5);
            v.extend([L(8.5, 3.5, 13.5, 3.5), L(8.5, 5.5, 11.5, 5.5), L(8.5, 10.5, 13.5, 10.5), L(8.5, 12.5, 11.5, 12.5)]);
        }
        Icon::ViewFilm => {
            rect(&mut v, 2.5, 2.5, 13.5, 9.5);
            rect(&mut v, 2.5, 11.5, 4.5, 13.5);
            rect(&mut v, 6.5, 11.5, 9.5, 13.5);
            rect(&mut v, 11.5, 11.5, 13.5, 13.5);
        }
        Icon::Info => v.extend([A(8.0, 8.0, 6.5, 0.0, 360.0), D(7.0, 4.0), D(8.0, 4.0), L(7.5, 7.5, 7.5, 11.5), L(8.5, 7.5, 8.5, 11.5)]),
    }
    v
}

fn dist_seg(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32) -> f32 {
    let (dx, dy) = (x1 - x0, y1 - y0);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 0.0 { (((px - x0) * dx + (py - y0) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
    let (qx, qy) = (x0 + t * dx, y0 + t * dy);
    ((px - qx).powi(2) + (py - qy).powi(2)).sqrt()
}

fn covered(prims: &[P], x: f32, y: f32) -> bool {
    for p in prims {
        match *p {
            L(a, b, c, d) => {
                // axis-aligned lines are plain rectangles (exact pixel rows / columns, square ends)
                if a == c || b == d {
                    let (xa, xb) = (a.min(c) - 0.5, a.max(c) + 0.5);
                    let (ya, yb) = (b.min(d) - 0.5, b.max(d) + 0.5);
                    if x >= xa && x < xb && y >= ya && y < yb {
                        return true;
                    }
                } else if dist_seg(x, y, a, b, c, d) <= 0.55 {
                    return true;
                }
            }
            A(cx, cy, r, a0, a1) => {
                let (dx, dy) = (x - cx, y - cy);
                let dist = ((dx * dx + dy * dy).sqrt() - r).abs();
                if dist <= 0.5 {
                    let mut ang = dy.atan2(dx).to_degrees();
                    while ang < a0 {
                        ang += 360.0;
                    }
                    while ang > a0 + 360.0 {
                        ang -= 360.0;
                    }
                    if ang <= a1 {
                        return true;
                    }
                }
            }
            D(cx, cy) => {
                if x >= cx && x < cx + 1.0 && y >= cy && y < cy + 1.0 {
                    return true;
                }
            }
        }
    }
    false
}

/// White icon with coverage in alpha, 16·k pixels square.
pub fn render(i: Icon, k: usize) -> ColorImage {
    let prims = shapes(i);
    let n = 16 * k;
    let ss = 4;
    let mut px = Vec::with_capacity(n * n);
    for y in 0..n {
        for x in 0..n {
            let mut cnt = 0;
            for sy in 0..ss {
                for sx in 0..ss {
                    let gx = (x as f32 + (sx as f32 + 0.5) / ss as f32) / k as f32;
                    let gy = (y as f32 + (sy as f32 + 0.5) / ss as f32) / k as f32;
                    if covered(&prims, gx, gy) {
                        cnt += 1;
                    }
                }
            }
            let a = (cnt * 255 / (ss * ss)) as u8;
            px.push(Color32::from_rgba_premultiplied(a, a, a, a));
        }
    }
    ColorImage::new([n, n], px)
}
