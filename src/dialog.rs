// A small modal question with a row of buttons, drawn like the "Delete permanently?" window.
use crate::config::Theme;
use eframe::egui::{self, pos2, vec2, Color32, CornerRadius, FontId, Key, Rect, Sense, Stroke};

pub struct Choice {
    pub title: String,
    pub lines: Vec<String>,
    /// the last button is the cancelling one (Esc, a click outside)
    pub buttons: Vec<&'static str>,
    pub focus: usize,
}

impl Choice {
    pub fn new(title: impl Into<String>, lines: Vec<String>, buttons: Vec<&'static str>, focus: usize) -> Choice {
        Choice { title: title.into(), lines, buttons, focus }
    }

    /// Draws the window; returns the index of the button chosen (Enter = the focused one).
    pub fn ui(&mut self, ctx: &egui::Context, t: &Theme, acc: Color32) -> Option<usize> {
        if let Some(f) = ctx.memory(|m| m.focused()) {
            ctx.memory_mut(|m| m.surrender_focus(f));
        }
        let n = self.buttons.len();
        let cancel = n - 1;
        let mut answer = None;
        ctx.input(|i| {
            if i.key_pressed(Key::Escape) {
                answer = Some(cancel);
            }
            if i.key_pressed(Key::ArrowRight) || (i.key_pressed(Key::Tab) && !i.modifiers.shift) {
                self.focus = (self.focus + 1) % n;
            }
            if i.key_pressed(Key::ArrowLeft) || (i.key_pressed(Key::Tab) && i.modifiers.shift) {
                self.focus = (self.focus + n - 1) % n;
            }
            if i.key_pressed(Key::Enter) {
                answer = Some(self.focus);
            }
        });
        let screen = ctx.content_rect();
        let bw = 104.0;
        let w = (n as f32 * (bw + 10.0) + 34.0).max(460.0);
        let h = 110.0 + self.lines.len() as f32 * 22.0;
        let r = Rect::from_center_size(screen.center(), vec2(w, h));
        egui::Area::new(egui::Id::unique(("choice", &self.title))).order(egui::Order::Foreground).constrain(false).fixed_pos(screen.min).show(ctx, |ui| {
            ui.set_min_size(screen.size());
            let bg = ui.allocate_rect(screen, Sense::click());
            ui.painter().rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(90));
            if bg.clicked() && !bg.interact_pointer_pos().map(|p| r.contains(p)).unwrap_or(false) {
                answer = Some(cancel);
            }
            let _ = ui.allocate_rect(r, Sense::click());
            let p = ui.painter();
            p.rect_filled(r, CornerRadius::same(6), t.panel);
            p.text(pos2(r.left() + 22.0, r.top() + 30.0), egui::Align2::LEFT_CENTER, &self.title, FontId::proportional(16.0), t.text);
            for (k, l) in self.lines.iter().enumerate() {
                let job = egui::text::LayoutJob {
                    wrap: egui::text::TextWrapping { max_width: r.width() - 44.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') },
                    ..egui::text::LayoutJob::simple(l.clone(), FontId::proportional(13.0), if k == 0 { t.text } else { t.dim }, f32::INFINITY)
                };
                let g = p.layout_job(job);
                p.galley(pos2(r.left() + 22.0, r.top() + 50.0 + k as f32 * 22.0), g, t.text);
            }
            let by = r.bottom() - 22.0 - 28.0;
            let mut x = r.right() - 22.0 - n as f32 * bw - (n - 1) as f32 * 10.0;
            for (k, label) in self.buttons.iter().enumerate() {
                let rect = Rect::from_min_size(pos2(x, by), vec2(bw, 28.0));
                x += bw + 10.0;
                let resp = ui.interact(rect, egui::Id::unique(("choice_btn", &self.title, k)), Sense::click());
                let fill = if resp.hovered() { t.hover.gamma_multiply(1.3) } else { t.hover };
                ui.painter().rect_filled(rect, CornerRadius::same(4), fill);
                if self.focus == k {
                    ui.painter().rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.5, acc), egui::StrokeKind::Inside);
                }
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, *label, FontId::proportional(13.5), t.text);
                if resp.clicked() {
                    answer = Some(k);
                }
            }
        });
        answer
    }
}
