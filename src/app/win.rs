//! Window handling: remembered size, close / tray / quit, the 16:9 fit, the fullscreen clip list.

use super::*;

impl FeatherApp {
    /// Python `_restore_saved_size` (first frame): saved size clamped to the work area, kept
    /// on screen, then maximised if it was.
    pub(super) fn restore_saved_size(&mut self, ctx: &egui::Context) {
        self.win.restore_pending = false;
        let ready = Instant::now() + Duration::from_millis(800);
        let Some((w, h, max)) = self.win.saved.filter(|_| self.win.remember_size) else {
            self.win.size_ready_at = Some(Instant::now());
            return;
        };
        let hwnd = self.win.hwnd;
        if let (Some((wx, wy, ww, wh)), Some((x, y, _, _))) = (window::work_area(hwnd), window::window_rect(hwnd)) {
            let w = (w as i32).min(ww).max(600);
            let h = (h as i32).min(wh).max(400);
            let x = x.max(wx).min(wx + ww - w);
            let y = y.max(wy).min(wy + wh - h);
            window::set_outer_rect(hwnd, x, y, w, h);
            if max {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            }
        }
        self.win.size_ready_at = Some(ready);
    }

    /// Python `_save_window_size`: the outer size (the normal size when maximised) + max flag.
    pub(super) fn save_window_size(&mut self, ctx: &egui::Context) {
        self.win.size_save_due = None;
        let _ = ctx;
        let fullscreen = window::is_fullscreen();
        let hwnd = self.win.hwnd;
        if !(self.win.remember_size && self.win.size_ready()) || fullscreen || self.win.hidden || window::is_iconic(hwnd) {
            return;
        }
        let data = if window::is_zoomed(hwnd) {
            window::normal_size(hwnd).map(|(w, h)| (w as i64, h as i64, true))
        } else {
            window::window_rect(hwnd).map(|(_, _, w, h)| (w as i64, h as i64, false))
        };
        if let Some(d @ (w, h, max)) = data {
            if w > 0 && h > 0 && Some(d) != self.win.saved {
                self.win.saved = Some(d);
                prefs::save_setting("window", serde_json::json!({"w": w, "h": h, "max": max}));
            }
        }
    }

    /// Python `on_close` (the X button / Alt+F4): hide to the tray, or quit if that is off.
    pub(super) fn on_close(&mut self, ctx: &egui::Context) {
        self.save_window_size(ctx);
        if !self.win.close_to_tray {
            self.real_quit(ctx);
            return;
        }
        self.hide_to_tray(ctx);
    }

    /// Python `_real_quit` (also Ctrl+Q and the tray's Quit). Prefs are saved in `on_exit`.
    pub(super) fn real_quit(&mut self, ctx: &egui::Context) {
        self.save_window_size(ctx);
        self.win.quitting = true;
        self.win.tray.hide();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Python `on_close` with close-to-tray + `_restore_window`'s reset: the clip is closed,
    /// the window hidden and the tray icon shown.
    pub(super) fn hide_to_tray(&mut self, ctx: &egui::Context) {
        if let Ok(p) = &mut self.player {
            self.prefs.volume = p.volume.round() as i64;
            p.close();
        }
        self.release_preload(None);
        self.prefs.save();
        self.lib.current = None;
        self.tracks.clip_reset(None);
        self.view.close_audio_menu();
        self.view.now_playing.clear();
        self.view.now_playing_mb.clear();
        self.pb.set_trim_mode(false, None);
        window::set_fullscreen(false);
        if !self.win.tray.show() {
            // Python: no tray icon possible -> quit
            self.real_quit(ctx);
            return;
        }
        self.win.hidden = true;
        window::hide_to_tray(self.win.hwnd);
    }

    /// Update window's "Restart now" (owner 2026-11-28): stop the clip, hide the window right
    /// away (looks like the app closed) and run the installer; it closes this hidden app when
    /// it replaces the files and starts the new version. The UI keeps running hidden (so the
    /// close request and a failed install are still noticed); no tray icon.
    pub(super) fn restart_for_update(&mut self) {
        let crate::update::Phase::Ready(path) = self.updater.info().phase else { return };
        if let Ok(p) = &mut self.player {
            self.prefs.volume = p.volume.round() as i64;
            p.close();
        }
        self.release_preload(None);
        self.prefs.save();
        self.update_popup = false;
        self.update_restarting = true;
        window::set_fullscreen(false);
        window::hide_to_tray(self.win.hwnd);
        self.updater.install(&path);
    }

    /// Python `_restore_window` / the restore signal from a second launch.
    pub(super) fn show_window(&mut self, ctx: &egui::Context) {
        if self.win.hidden {
            self.win.hidden = false;
            self.win.rehide_frames = 0;
            self.win.tray.hide();
            window::restore_from_tray(self.win.hwnd);
            window::apply_dark_frame(self.win.hwnd, theme::bg());
            ctx.request_repaint();
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// Tray / restore messages, close requests, Ctrl+Q and the size watch. Every frame.
    pub(super) fn window_tick(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.win.tray.rx.try_recv() {
            match m {
                TrayMsg::Open => self.show_window(ctx),
                TrayMsg::Quit => self.real_quit(ctx),
            }
        }
        while self.win.restore_rx.try_recv().is_ok() {
            self.show_window(ctx);
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.win.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.on_close(ctx);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::Q)) {
            self.real_quit(ctx);
        }
        // the updater's installer (Restart Manager) or Windows shutdown asked us to close
        if (window::quit_requested() || crate::update::QUIT_AND_OPEN.load(std::sync::atomic::Ordering::SeqCst)) && !self.win.quitting {
            self.real_quit(ctx);
        }
        if self.win.hidden {
            return;
        }
        if self.win.restore_pending {
            self.restore_saved_size(ctx);
        }
        // Python `_queue_size_save`: 500 ms after the window stops changing
        if self.win.remember_size && self.win.size_ready() {
            let r = window::window_rect(self.win.hwnd);
            if r != self.win.last_rect {
                self.win.last_rect = r;
                self.win.size_save_due = Some(Instant::now() + Duration::from_millis(500));
            }
        }
        if let Some(due) = self.win.size_save_due {
            let now = Instant::now();
            if now >= due {
                self.save_window_size(ctx);
            } else {
                ctx.request_repaint_after(due - now);
            }
        }
        if let Some(t) = self.win.size_ready_at {
            if Instant::now() < t {
                ctx.request_repaint_after(t - Instant::now());
            }
        }
    }

    /// Fullscreen clip list (owner 2026-11-28): slides in over the video when the pointer
    /// touches the right edge of the screen, stays while the pointer is on it or one of its
    /// dropdowns is open, and goes away when the pointer leaves it.
    pub(super) fn fullscreen_sidebar(&mut self, ctx: &egui::Context) -> Vec<GridAction> {
        const W: f32 = 320.0;
        let screen = ctx.content_rect();
        let panel = egui::Rect::from_min_max(egui::pos2(screen.right() - W, screen.top()), screen.max);
        let pos = ctx.input(|i| i.pointer.hover_pos());
        if pos.is_some_and(|p| p.x >= screen.right() - 4.0) {
            self.fs_sidebar = true;
        } else if self.fs_sidebar && !self.grid.popup_open() && pos.is_some_and(|p| p.x < panel.left() - 12.0) {
            self.fs_sidebar = false;
        }
        if !self.fs_sidebar {
            return Vec::new();
        }
        let mut acts = Vec::new();
        let badges = Badges { audio: &self.tracks.badges };
        egui::Area::new(egui::Id::new("fs_sidebar")).fixed_pos(panel.min).order(egui::Order::Foreground).show(ctx, |ui| {
            egui::Frame::new().fill(theme::sidebar_bg()).stroke(egui::Stroke::new(1.0_f32, theme::c("#242444"))).show(ui, |ui| {
                ui.set_width(W);
                ui.set_height(panel.height());
                ui.ctx().set_cursor_icon(egui::CursorIcon::Default); // the fullscreen overlay may have hidden it
                acts = self.grid.show(ui, &mut self.lib, &self.prefs, &badges);
            });
        });
        acts
    }

    /// Python `_fit_video_16_9` (once, 0.5 s after start: window height so the video area is
    /// 16:9; since 2026-11-29 also after a remembered size) and `_sync_sash_16_9` (after the window
    /// size changes, not in the first 3 s: the clip sidebar gets whatever width makes the
    /// video exactly 16:9, within its limits).
    pub(super) fn fit_16_9(&mut self, ctx: &egui::Context, video: egui::Rect, maximized: bool) {
        if video.width() < 50.0 || video.height() < 50.0 {
            return;
        }
        let now = Instant::now();
        let ar = 16.0 / 9.0;
        if !self.fit.startup_done {
            if now - self.fit.start < Duration::from_millis(500) {
                ctx.request_repaint_after(Duration::from_millis(500) - (now - self.fit.start));
            } else {
                self.fit.startup_done = true;
                // also for a remembered size (owner 2026-11-29: no black bars on a 16:9 clip
                // by default; with the 300 px sidebar minimum the sidebar fit alone can't do it
                // for narrow windows): keeps the width, sets the height
                if !maximized && !window::is_iconic(self.win.hwnd) {
                    if let Some((x, y, w, h)) = window::window_rect(self.win.hwnd) {
                        let ppp = ctx.pixels_per_point();
                        let fixed_h = h as f32 - video.height() * ppp;
                        let (mut x, mut y, mut w) = (x, y, w);
                        let mut target_h = (video.width() * ppp / ar).round() as i32 + fixed_h.round() as i32;
                        // never taller than the screen's work area (small screens): then the
                        // window gets narrower too, so the video stays 16:9; kept on screen
                        if let Some((wx, wy, ww, wh)) = window::work_area(self.win.hwnd) {
                            if target_h > wh {
                                w -= ((target_h - wh) as f32 * ar).round() as i32;
                                target_h = wh;
                            }
                            w = w.min(ww);
                            x = x.min(wx + ww - w).max(wx);
                            y = y.min(wy + wh - target_h).max(wy);
                        }
                        if (target_h - h).abs() > 1 || Some((x, y, w)) != window::window_rect(self.win.hwnd).map(|r| (r.0, r.1, r.2)) {
                            window::set_outer_rect(self.win.hwnd, x, y, w, target_h);
                        }
                    }
                }
            }
        }
        let state = ctx.content_rect().size();
        if self.fit.last_state == Some(state) {
            self.fit.pending = None;
            return;
        }
        if now - self.fit.start < Duration::from_secs(3) {
            self.fit.last_state = Some(state); // startup: leave the layout as it is
            return;
        }
        match self.fit.pending {
            Some((s, since)) if s == state => {
                if now - since < Duration::from_millis(150) {
                    ctx.request_repaint_after(Duration::from_millis(150) - (now - since));
                    return;
                }
            }
            _ => {
                self.fit.pending = Some((state, now));
                ctx.request_repaint_after(Duration::from_millis(150));
                return;
            }
        }
        self.fit.pending = None;
        self.fit.last_state = Some(state);
        let pane_w = state.x;
        let mut want = (video.height() * ar).round();
        want = want.max(pane_w - SIDEBAR_MAX_W);
        want = want.min(pane_w - RIGHT_MIN).max(LEFT_MIN);
        let sidebar = pane_w - want;
        let cur = egui::containers::panel::PanelState::load(ctx, egui::Id::new(CLIPS_PANEL)).map(|s| s.rect.width()).unwrap_or(300.0);
        if (cur - sidebar).abs() > 1.0 {
            self.fit.sidebar_w = Some(sidebar.clamp(RIGHT_MIN, SIDEBAR_MAX_W));
            ctx.request_repaint();
        }
    }
}
