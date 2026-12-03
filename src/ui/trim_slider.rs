//! Playback bar with trim handles (Python `TrimSlider`) and the slim volume slider
//! (Python `SlimSlider`). Values run 0..10000 for the playback bar, 0..100 for volume.

use crate::theme::{self, c};
use eframe::egui::{self, Color32, Pos2, Rect, Sense, Vec2};

const HANDLE_R: f32 = 6.0; // pad = HANDLE_R + 2 (room for the knob and the trim grips)
const TRIM_HIT: f32 = 12.0; // px hit radius for grabbing a trim handle
const SNAP_PX: f32 = 6.0; // a dragged trim line snaps to the playhead within this
const PH_SNAP_PX: f32 = 5.0; // the dragged playhead snaps to a trim line within this

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrimEnd {
    Start,
    End,
}

/// What happened on the bar this frame (Python's on_press / on_change / on_release callbacks).
pub enum BarEvent {
    /// Playhead pressed (Python `_seek_start`), then `Drag` with the value.
    Press,
    Drag(f64),
    Release(f64),
    /// A trim handle was grabbed / moved / let go.
    TrimPress,
    TrimMove(f64),
    TrimRelease,
}

/// State of the playback bar (Python `TrimSlider` fields).
pub struct TrimBar {
    pub value: f64,
    pub trim_start: f64,
    pub trim_end: f64,
    /// Handles shown only while trim mode is on for the open clip.
    pub trim_visible: bool,
    dragging: bool,
    trim_drag: Option<TrimEnd>,
    snap_playhead: bool,
}

impl Default for TrimBar {
    fn default() -> Self {
        TrimBar { value: 0.0, trim_start: 0.0, trim_end: 10000.0, trim_visible: false, dragging: false, trim_drag: None, snap_playhead: false }
    }
}

struct Geo {
    rect: Rect,
    pad: f32,
}

impl Geo {
    fn val_to_x(&self, v: f64) -> f32 {
        let w = self.rect.width() - 2.0 * self.pad;
        self.rect.left() + self.pad + (v / 10000.0) as f32 * w
    }
    fn raw_x_to_val(&self, x: f32) -> f64 {
        let w = (self.rect.width() - 2.0 * self.pad).max(1.0);
        (((x - self.rect.left() - self.pad) / w).clamp(0.0, 1.0) * 10000.0) as f64
    }
}

/// Paint the part of a rounded pill `track` between x0 and x1 (keeps the round ends).
fn pill_part(p: &egui::Painter, track: Rect, x0: f32, x1: f32, col: Color32) {
    if x1 <= x0 {
        return;
    }
    let clip = Rect::from_min_max(Pos2::new(x0, track.top()), Pos2::new(x1, track.bottom()));
    p.with_clip_rect(clip.intersect(p.clip_rect())).rect_filled(track, track.height() / 2.0, col);
}

impl TrimBar {
    pub fn set_trim(&mut self, start: f64, end: f64) {
        self.trim_start = start.clamp(0.0, 10000.0);
        self.trim_end = end.clamp(0.0, 10000.0);
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging || self.trim_drag.is_some()
    }

    fn x_to_val(&self, g: &Geo, x: f32) -> f64 {
        let val = g.raw_x_to_val(x);
        if self.snap_playhead && self.trim_visible {
            let vx = g.val_to_x(val);
            let (ds, de) = ((vx - g.val_to_x(self.trim_start)).abs(), (vx - g.val_to_x(self.trim_end)).abs());
            if ds.min(de) <= PH_SNAP_PX {
                return if ds <= de { self.trim_start } else { self.trim_end };
            }
        }
        val
    }

    fn nearest_trim(&self, g: &Geo, x: f32) -> Option<TrimEnd> {
        let ds = (x - g.val_to_x(self.trim_start)).abs();
        let de = (x - g.val_to_x(self.trim_end)).abs();
        if ds <= TRIM_HIT && ds <= de {
            Some(TrimEnd::Start)
        } else if de <= TRIM_HIT {
            Some(TrimEnd::End)
        } else {
            None
        }
    }

    /// A press at `p` would grab a trim handle.
    fn trim_visible_hit(&self, g: &Geo, p: Option<egui::Pos2>) -> bool {
        self.trim_visible && p.is_some_and(|p| self.nearest_trim(g, p.x).is_some())
    }

    fn snap_to_playhead(&self, g: &Geo, raw: f64) -> f64 {
        if (g.val_to_x(raw) - g.val_to_x(self.value)).abs() <= SNAP_PX { self.value } else { raw }
    }

    /// `dur` = clip length in seconds (sets the minimum trim gap).
    pub fn show(&mut self, ui: &mut egui::Ui, width: f32, dur: f64) -> Vec<BarEvent> {
        self.show_with(ui, width, dur, false)
    }

    /// The fullscreen look (thin white line, round white knob); same input rules as `show`.
    pub fn show_fullscreen(&mut self, ui: &mut egui::Ui, width: f32, dur: f64) -> Vec<BarEvent> {
        self.show_with(ui, width, dur, true)
    }

    fn show_with(&mut self, ui: &mut egui::Ui, width: f32, dur: f64, fs: bool) -> Vec<BarEvent> {
        let h = if fs { 28.0 } else { 32.0 };
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, h), Sense::click_and_drag());
        let g = Geo { rect, pad: HANDLE_R + 2.0 };
        let min_gap = if dur > 0.0 { (10000.0 / dur).floor().max(1.0) } else { 100.0 };
        let mut ev = Vec::new();
        let ptr = resp.interact_pointer_pos().or(resp.hover_pos());
        // where the primary button really went down / up this frame: when a frame is slow the
        // pointer has often moved on already, and the playhead must land on the clicked spot
        let button_pos = |pressed: bool| {
            ui.input(|i| {
                i.events.iter().rev().find_map(|e| match e {
                    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: p, .. } if *p == pressed => Some(*pos),
                    _ => None,
                })
            })
        };

        // ---- input ----
        // press and release inside one frame (a quick click on a slow frame): a whole seek
        if resp.clicked() && !self.is_dragging() && !self.trim_visible_hit(&g, button_pos(true).or(ptr)) {
            if let Some(p) = button_pos(false).or(ptr) {
                self.value = self.x_to_val(&g, p.x);
                ev.push(BarEvent::Press);
                ev.push(BarEvent::Drag(self.value));
                ev.push(BarEvent::Release(self.value));
            }
        } else if resp.is_pointer_button_down_on() && !self.is_dragging() {
            // press
            if let Some(p) = button_pos(true).or(ptr) {
                let which = if self.trim_visible { self.nearest_trim(&g, p.x) } else { None };
                if let Some(w) = which {
                    self.trim_drag = Some(w);
                    ev.push(BarEvent::TrimPress);
                } else {
                    self.snap_playhead = true;
                    self.dragging = true;
                    self.value = self.x_to_val(&g, p.x);
                    ev.push(BarEvent::Press);
                    ev.push(BarEvent::Drag(self.value));
                }
            }
        } else if resp.is_pointer_button_down_on() {
            if let Some(p) = ptr {
                match self.trim_drag {
                    Some(TrimEnd::Start) => {
                        let v = self.snap_to_playhead(&g, self.x_to_val(&g, p.x));
                        self.trim_start = v.min(self.trim_end - min_gap).max(0.0);
                        ev.push(BarEvent::TrimMove(self.trim_start));
                    }
                    Some(TrimEnd::End) => {
                        let v = self.snap_to_playhead(&g, self.x_to_val(&g, p.x));
                        self.trim_end = v.min(10000.0).max(self.trim_start + min_gap);
                        ev.push(BarEvent::TrimMove(self.trim_end));
                    }
                    None => {
                        let v = self.x_to_val(&g, p.x);
                        if v != self.value {
                            self.value = v;
                            ev.push(BarEvent::Drag(v));
                        }
                    }
                }
            }
        } else if self.is_dragging() {
            // release
            let was_trim = self.trim_drag.take().is_some();
            if self.dragging {
                self.dragging = false;
                // the release spot, not where the pointer is now
                if let Some(p) = button_pos(false) {
                    self.value = self.x_to_val(&g, p.x);
                }
                ev.push(BarEvent::Release(self.value));
            }
            self.snap_playhead = false;
            if was_trim {
                ev.push(BarEvent::TrimRelease);
            }
        }
        if self.trim_visible && (self.trim_drag.is_some() || resp.hover_pos().is_some_and(|p| self.nearest_trim(&g, p.x).is_some())) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }

        if fs {
            self.paint_fullscreen(ui, &g, resp.hovered() || self.is_dragging());
        } else {
            let hot = resp.hovered() || self.is_dragging();
            // time label: where the pointer is, or the playhead / handle being dragged
            let label_x = match self.trim_drag {
                Some(TrimEnd::Start) => Some(g.val_to_x(self.trim_start)),
                Some(TrimEnd::End) => Some(g.val_to_x(self.trim_end)),
                None if self.dragging => Some(g.val_to_x(self.value)),
                None => resp.hover_pos().map(|p| p.x.clamp(g.rect.left() + g.pad, g.rect.right() - g.pad)),
            };
            self.paint(ui, &g, hot, label_x, dur);
        }
        ev
    }

    /// Fullscreen bar: a thin translucent white line that thickens on hover, white played
    /// part, round white knob; trim brackets in white.
    fn paint_fullscreen(&self, ui: &egui::Ui, g: &Geo, hot: bool) {
        let p = ui.painter();
        let r = g.rect;
        let th = if hot { 3.0 } else { 2.0 };
        let cy = r.center().y;
        let track = Rect::from_min_max(Pos2::new(r.left() + g.pad, cy - th), Pos2::new(r.right() - g.pad, cy + th));
        let white = Color32::from_rgb(0xf4, 0xf4, 0xf4);
        p.rect_filled(track, th, Color32::from_white_alpha(70));
        let mut hx = g.val_to_x(self.value);
        if !self.trim_visible {
            pill_part(p, track, track.left(), hx, white);
        } else {
            let sx = g.val_to_x(self.trim_start);
            let ex = g.val_to_x(self.trim_end);
            let dim = Color32::from_black_alpha(150);
            pill_part(p, track, track.left(), sx, dim);
            pill_part(p, track, ex, track.right(), dim);
            hx = hx.clamp(sx, ex.max(sx));
            if hx > sx {
                p.rect_filled(Rect::from_min_max(Pos2::new(sx, cy - th), Pos2::new(hx, cy + th)), 0.0, white);
            }
            let (y0, y1, fl) = (cy - 9.0, cy + 9.0, 5.0);
            for (bx, d) in [(sx, 1.0_f32), (ex, -1.0)] {
                p.rect_filled(Rect::from_min_max(Pos2::new(bx - 1.0, y0), Pos2::new(bx + 1.0, y1)), 0.0, white);
                let (a, b) = (bx - 1.0, bx + d * fl);
                let (fx0, fx1) = (a.min(b), a.max(b) + 1.0);
                p.rect_filled(Rect::from_min_max(Pos2::new(fx0, y0), Pos2::new(fx1, y0 + 2.0)), 0.0, white);
                p.rect_filled(Rect::from_min_max(Pos2::new(fx0, y1 - 2.0), Pos2::new(fx1, y1)), 0.0, white);
            }
        }
        p.circle_filled(Pos2::new(hx, cy), if hot { 7.0 } else { 5.5 }, white);
    }

    /// The bar (owner's redesign 2026-11-29; it was a 16 px pill): thin rounded track, accent
    /// played part, the playhead an accent line taller than the bar. In trim mode the cut-off
    /// parts are dark, the kept part a little lighter, and the trim marks thin white [ ] lines;
    /// a playhead on a trim mark merges with it (accent, thicker) instead of being nudged
    /// aside. `label_x` gets a small time label above the bar.
    fn paint(&self, ui: &egui::Ui, g: &Geo, hot: bool, label_x: Option<f32>, dur: f64) {
        let p = ui.painter();
        let r = g.rect;
        let th = if hot { 7.0 } else { 6.0 }; // 2026-11-30: the bar itself taller (was 3 / 4); the lines keep their height
        let cy = r.center().y;
        let track = Rect::from_min_max(Pos2::new(r.left() + g.pad, cy - th), Pos2::new(r.right() - g.pad, cy + th));
        let hx = g.val_to_x(self.value);
        let mut on_mark = false;
        if !self.trim_visible {
            p.rect_filled(track, th, theme::bar_track());
            pill_part(p, track, track.left(), hx, c("#ffffff")); // white played part like before (owner 2026-11-30)
        } else {
            let sx = g.val_to_x(self.trim_start);
            let ex = g.val_to_x(self.trim_end);
            let cut = theme::mix(theme::bar_track(), Color32::BLACK, 0.55);
            let kept = theme::mix(theme::bar_track(), Color32::WHITE, 0.12);
            p.rect_filled(track, th, cut);
            let kept_r = Rect::from_min_max(Pos2::new(sx, track.top()), Pos2::new(ex, track.bottom()));
            p.rect_filled(kept_r, 0.0, kept);
            let fx = hx.clamp(sx, ex);
            if fx > sx {
                p.rect_filled(Rect::from_min_max(Pos2::new(sx, track.top()), Pos2::new(fx, track.bottom())), 0.0, c("#ffffff"));
            }
            // trim marks: thin white lines with bracket feet pointing into the kept part [ ];
            // when the playhead is on one (snapped or not) the two MERGE: that mark turns
            // accent and a bit thicker and no separate playhead is drawn (owner 2026-11-29:
            // both lines like before, but no playhead nudged beside the trim line)
            for (bx, inward) in [(sx, 1.0_f32), (ex, -1.0)] {
                let merged = (hx - bx).abs() < 1.5;
                if merged {
                    on_mark = true;
                }
                let col = if merged { theme::accent() } else { c("#f4f4f4") };
                let w = if merged { 3.5 } else if hot { 2.5 } else { 2.0 };
                // one smooth bracket stroke with rounded corners and round ends (2026-11-30:
                // looked blocky as three separate rectangles), on a soft dark outline
                let pts = bracket_points(bx, cy - 11.0, cy + 11.0, inward, 6.0, 3.0);
                let outline = Color32::from_black_alpha(120);
                let shadow_pts: Vec<Pos2> = pts.iter().map(|q| *q + Vec2::new(0.0, 0.5)).collect();
                p.add(egui::Shape::line(shadow_pts.clone(), egui::Stroke::new(w + 2.0, outline)));
                for q in [shadow_pts[0], *shadow_pts.last().unwrap()] {
                    p.circle_filled(q, w / 2.0 + 1.0, outline);
                }
                p.add(egui::Shape::line(pts.clone(), egui::Stroke::new(w, col)));
                for q in [pts[0], *pts.last().unwrap()] {
                    p.circle_filled(q, w / 2.0, col);
                }
            }
        }
        // playhead: an accent line with round ends, taller than the bar (merged into a trim
        // mark when it sits on one)
        if !on_mark {
            let w = if self.dragging || hot { 5.0 } else { 4.0 };
            let (top, bottom) = (cy - 11.0, cy + 11.0);
            let line = Rect::from_min_max(Pos2::new(hx - w / 2.0, top), Pos2::new(hx + w / 2.0, bottom));
            p.rect_filled(line.expand(1.0).translate(Vec2::new(0.0, 1.0)), w / 2.0 + 1.0, Color32::from_black_alpha(110));
            p.rect_filled(line, w / 2.0, theme::accent());
        }
        // time label above the bar
        if let (Some(x), true) = (label_x, dur > 0.0) {
            let t = g.raw_x_to_val(x) / 10000.0 * dur;
            let text = format!("{}:{:02}", (t as i64) / 60, (t as i64) % 60);
            let font = theme::font_tiny();
            let lp = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("bar_time")));
            let galley = lp.layout_no_wrap(text, font, theme::text_primary());
            let size = galley.size() + Vec2::new(12.0, 6.0);
            let cx = x.clamp(r.left() + size.x / 2.0, r.right() - size.x / 2.0);
            let bubble = Rect::from_center_size(Pos2::new(cx, r.top() - size.y / 2.0 - 2.0), size);
            lp.rect_filled(bubble, 5.0, theme::card_bg());
            lp.rect_stroke(bubble, 5.0, egui::Stroke::new(1.0_f32, theme::border()), egui::StrokeKind::Inside);
            lp.galley(bubble.center() - galley.size() / 2.0, galley, theme::text_primary());
        }
    }
}

/// A trim mark `[` / `]` as one polyline: feet of `foot` px pointing `inward` (+1 right,
/// -1 left) at `top` and `bottom`, joined to the vertical line by arcs of radius `r`.
fn bracket_points(x: f32, top: f32, bottom: f32, inward: f32, foot: f32, r: f32) -> Vec<Pos2> {
    let mut pts = vec![Pos2::new(x + inward * foot, top)];
    let arc = |pts: &mut Vec<Pos2>, cx: f32, cy: f32, a0: f32, a1: f32| {
        for i in 0..=6 {
            let a = a0 + (a1 - a0) * i as f32 / 6.0;
            pts.push(Pos2::new(cx + r * a.cos(), cy + r * a.sin()));
        }
    };
    use std::f32::consts::{FRAC_PI_2, PI};
    if inward > 0.0 {
        // [ : top corner centre right-down of the corner, going counter-clockwise
        arc(&mut pts, x + r, top + r, -FRAC_PI_2, -PI);
        arc(&mut pts, x + r, bottom - r, PI, FRAC_PI_2);
    } else {
        arc(&mut pts, x - r, top + r, -FRAC_PI_2, 0.0);
        arc(&mut pts, x - r, bottom - r, 0.0, FRAC_PI_2);
    }
    pts.push(Pos2::new(x + inward * foot, bottom));
    pts
}

/// The fullscreen volume bar: like the seek bar there (thin white line, round knob).
pub fn fs_slider(ui: &mut egui::Ui, width: f32, value: f64, max: f64) -> Option<f64> {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::click_and_drag());
    let pad = HANDLE_R + 2.0;
    let w = (rect.width() - 2.0 * pad).max(1.0);
    let mut out = None;
    if resp.is_pointer_button_down_on() || resp.drag_stopped() || resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            out = Some(((p.x - rect.left() - pad) / w).clamp(0.0, 1.0) as f64 * max);
        }
    }
    let v = out.unwrap_or(value);
    let hot = resp.hovered() || resp.is_pointer_button_down_on();
    let p = ui.painter();
    let th = if hot { 3.0 } else { 2.0 };
    let cy = rect.center().y;
    let track = Rect::from_min_max(Pos2::new(rect.left() + pad, cy - th), Pos2::new(rect.right() - pad, cy + th));
    let white = Color32::from_rgb(0xf4, 0xf4, 0xf4);
    p.rect_filled(track, th, Color32::from_white_alpha(70));
    let hx = rect.left() + pad + (v / max) as f32 * w;
    pill_part(p, track, track.left(), hx, white);
    p.circle_filled(Pos2::new(hx, cy), if hot { 6.5 } else { 5.0 }, white);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    out
}

/// Python `SlimSlider` (volume): 22px tall, 12px thick track, white fill, accent handle.
/// Returns the new value while it is pressed/dragged.
pub fn slim_slider(ui: &mut egui::Ui, width: f32, value: f64, max: f64) -> Option<f64> {
    let h = 22.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, h), Sense::click_and_drag());
    let pad = HANDLE_R + 2.0;
    let w = (rect.width() - 2.0 * pad).max(1.0);
    let mut out = None;
    if resp.is_pointer_button_down_on() || resp.drag_stopped() || resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            let v = ((p.x - rect.left() - pad) / w).clamp(0.0, 1.0) as f64 * max;
            out = Some(v);
        }
    }
    let v = out.unwrap_or(value);
    // same look as the playback bar: thin track, white fill, and (owner 2026-12-03) an
    // accent line with round ends taller than the bar instead of the round white knob
    let hot = resp.hovered() || resp.is_pointer_button_down_on();
    let p = ui.painter();
    let th = if hot { 4.0 } else { 3.0 };
    let cy = rect.top() + (h / 2.0).floor();
    let track = Rect::from_min_max(Pos2::new(rect.left() + pad, cy - th), Pos2::new(rect.right() - pad, cy + th));
    p.rect_filled(track, th, theme::bar_track());
    let hx = rect.left() + pad + (v / max) as f32 * w;
    pill_part(p, track, track.left(), hx, c("#ffffff"));
    let lw = if hot { 5.0 } else { 4.0 };
    let line = Rect::from_min_max(Pos2::new(hx - lw / 2.0, cy - 8.0), Pos2::new(hx + lw / 2.0, cy + 8.0));
    p.rect_filled(line.expand(1.0).translate(Vec2::new(0.0, 1.0)), lw / 2.0 + 1.0, Color32::from_black_alpha(110));
    p.rect_filled(line, lw / 2.0, theme::accent());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    out
}
