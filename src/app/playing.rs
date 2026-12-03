//! Opening and playing clips: start points, preload, per-clip speed / start-at-0, player controls.

use super::*;

impl FeatherApp {
    /// Python `_nav_clip`: Left = newer, Right = older clip in the current filter; with no
    /// clip open (or the open one filtered out) the first one.
    pub(super) fn nav_clip(&mut self, step: i32) {
        let list: Vec<String> = self.lib.filtered(&self.prefs).into_iter().cloned().collect();
        if list.is_empty() {
            return;
        }
        let pos = self.lib.current.as_ref().and_then(|c| list.iter().position(|v| v == c));
        match pos {
            None => self.play(list[0].clone()),
            Some(i) => {
                let j = i as i64 + step as i64;
                if j >= 0 && (j as usize) < list.len() {
                    self.play(list[j as usize].clone());
                }
            }
        }
    }

    /// Python `_mark_start_zero`: this clip opens at 0:00 from now on.
    pub(super) fn mark_start_zero(&mut self, path: &str) {
        self.start_zero.insert(path.to_owned());
        self.save_start_zero();
    }

    pub(super) fn save_start_zero(&self) {
        let mut v: Vec<&String> = self.start_zero.iter().collect();
        v.sort();
        prefs::save_setting("start_from_beginning_clips", Value::Array(v.into_iter().map(|s| Value::String(s.clone())).collect()));
    }

    pub(super) fn save_clip_speeds(&self) {
        let m: serde_json::Map<String, Value> = self.clip_speed.iter().map(|(k, v)| (k.clone(), Value::from(*v))).collect();
        prefs::save_setting("clip_speeds", Value::Object(m));
    }

    /// Python `_copy_clip_settings`: a compressed copy keeps the source's tracks, volumes, speed.
    pub(super) fn copy_clip_settings(&mut self, src: &str, dst: &str) {
        self.tracks.copy_clip(src, dst);
        if let Some(s) = self.clip_speed.get(src).copied() {
            self.clip_speed.insert(dst.to_owned(), s);
            self.save_clip_speeds();
        }
    }

    /// Python `_update_trim_mode_for_current`.
    pub(super) fn update_trim_mode(&mut self) {
        match &self.lib.current {
            Some(path) => {
                let enabled = self.prefs.trim_enabled.contains(path);
                let saved = self.prefs.trim_raw(path).unwrap_or((0.0, 10000.0));
                self.pb.set_trim_mode(enabled, Some(saved));
            }
            None => self.pb.set_trim_mode(false, None),
        }
    }

    /// Where a clip opens: trim start, the beginning, or the middle (Python `_play_index`).
    pub(super) fn start_for(&self, path: &str) -> Start {
        match self.prefs.trim(path) {
            Some((s, _)) if self.prefs.trim_enabled.contains(path) => Start::Trim(s),
            _ if self.start_always || self.start_zero.contains(path) => Start::Beginning,
            _ => Start::Middle,
        }
    }

    /// The track items for `path` when its track layout is known (empty = mpv's first track).
    pub(super) fn preset_for(&self, path: &str) -> Option<Vec<(i64, f64)>> {
        let tracks = self.track_cache.get(path)?;
        let mut t = self.tracks.clone();
        Some(t.on_tracks(Some(path), tracks).unwrap_or_default())
    }

    /// Preload the clip card that has been under the mouse for a moment into the standby
    /// player, and keep that player's state up to date.
    pub(super) fn preload_tick(&mut self, ctx: &egui::Context) {
        if self.standby.is_none() {
            return;
        }
        let now = Instant::now();
        match (&self.grid.hovered, &self.hover) {
            (Some(h), Some((cur, _))) if h == cur => {}
            (h, _) => self.hover = h.clone().map(|h| (h, now)),
        }
        const DELAY: Duration = Duration::from_millis(120);
        let mut open = None;
        if let Some((h, since)) = &self.hover {
            if self.lib.current.as_deref() != Some(h.as_str()) {
                if now - *since < DELAY {
                    ctx.request_repaint_after(DELAY - (now - *since));
                } else {
                    let start = self.start_for(h);
                    if self.preload.as_ref() != Some(&(h.clone(), start)) {
                        let dur = self.prefs.duration(h).and_then(scanner::parse_dur).filter(|d| *d > 0.0);
                        open = Some((h.clone(), start, dur, self.preset_for(h)));
                    }
                }
            }
        }
        let Some(sb) = &mut self.standby else { return };
        if let Some((h, start, dur, preset)) = open {
            sb.open_clip(&h, start, dur, false, preset.as_deref());
            self.preload = Some((h, start));
        }
        sb.poll();
        if sb.tracks_new {
            // set up its tracks now (on a copy of the track state: the open clip keeps its own)
            sb.tracks_new = false;
            if let Some(path) = sb.path.clone() {
                if self.track_cache.insert(path, sb.tracks.clone()).is_none() {
                    self.tracks_dirty.get_or_insert_with(Instant::now);
                }
            }
            let mut t = self.tracks.clone();
            let items = t.on_tracks(sb.path.as_deref(), &sb.tracks);
            apply_if_changed(sb, items);
            sb.tracks_handled = true;
        }
        if self.preload.is_some() && !sb.tracks_handled {
            ctx.request_repaint_after(Duration::from_millis(20)); // keep polling while it loads
        }
    }

    /// The standby player lets go of `path` (file about to be changed or deleted).
    pub(super) fn release_preload(&mut self, path: Option<&str>) {
        if let Some(sb) = &mut self.standby {
            if path.is_none() || sb.path.as_deref() == path {
                sb.stop();
                self.preload = None;
            }
        }
    }

    /// Python `_play_index`.
    pub(super) fn play(&mut self, path: String) {
        let start = self.start_for(&path);
        let Ok(p) = &mut self.player else { return };
        if self.lib.current.as_deref() == Some(path.as_str()) && p.playing() {
            return;
        }
        self.pb.reset_for_clip();
        self.tracks.clip_reset(Some(&path));
        self.view.close_audio_menu();
        // speed belongs to the clip: its own saved speed, otherwise 1x
        let speed = self.clip_speed.get(&path).copied().unwrap_or(1.0);
        let preloaded = self.preload.as_ref().is_some_and(|(pp, s)| *pp == path && *s == start)
            && self.standby.as_ref().is_some_and(|s| s.path.as_deref() == Some(path.as_str()));
        if let (true, Some(mut sb)) = (preloaded, self.standby.take()) {
            // swap the preloaded player in; the old one lets go of its clip and waits
            sb.set_volume(p.volume);
            sb.set_speed(speed);
            p.pause();
            p.stop();
            std::mem::swap(p, &mut sb);
            self.standby = Some(sb);
            self.preload = None;
            if p.tracks_handled {
                // the app's track state follows the new clip (same rules as the preload used)
                let items = self.tracks.on_tracks(Some(&path), &p.tracks);
                apply_if_changed(p, items);
            }
            p.start_when_ready();
        } else {
            p.set_speed(speed);
            let known_dur = self.prefs.duration(&path).and_then(scanner::parse_dur).filter(|d| *d > 0.0);
            let preset = self.track_cache.get(&path).map(|tr| self.tracks.clone().on_tracks(Some(&path), tr).unwrap_or_default());
            let Ok(p) = &mut self.player else { return };
            p.open_clip(&path, start, known_dur, true, preset.as_deref());
        }
        let name = scanner::basename(&path);
        let info = self.lib.info.get(&path);
        let ts = info.and_then(|i| i.clip_dt).map(|d| d.format("%d.%m.%Y %H:%M").to_string()).unwrap_or_default();
        // category label (keyword group / rename) first, like Python `_format_now_playing`
        let game = library::category_key_for_video(&path, &self.prefs.keyword_groups)
            .and_then(|k| self.lib.cats.norm_map.get(&k).cloned())
            .unwrap_or_else(|| scanner::game_name_from_filename(name));
        self.view.now_playing = if ts.is_empty() { game } else { format!("{game}  {ts}") };
        self.view.now_playing_mb = info.map(|i| format!("{:.1} MB", i.size as f64 / (1024.0 * 1024.0))).unwrap_or_default();
        self.lib.current = Some(path);
        self.update_trim_mode();
    }

    pub(super) fn view_action(&mut self, a: ViewAction) {
        let items = match a {
            ViewAction::AudioToggle(n) => Some(self.tracks.toggle_track(n)),
            ViewAction::AudioVol(n, v, fin) => Some(self.tracks.set_vol(n, v, fin)),
            ViewAction::AudioReset => Some(self.tracks.reset()),
            _ => None,
        };
        if let Some(items) = items {
            if let (Some(items), Ok(p)) = (items, &mut self.player) {
                p.apply_tracks(&items);
            }
            return;
        }
        let Some(path) = self.lib.current.clone() else {
            match a {
                ViewAction::SetSpeed(s) => {
                    if let Ok(p) = &mut self.player {
                        p.set_speed(s);
                    }
                }
                ViewAction::ChooseStarFolder => {
                    self.choose_star_folder(true);
                }
                _ => {}
            }
            return;
        };
        match a {
            ViewAction::AudioToggle(_) | ViewAction::AudioVol(..) | ViewAction::AudioReset => {} // handled above
            ViewAction::ToggleStar => {
                // Python `_toggle_star`: save first, then copy to the starred-clips folder
                let newly = !self.prefs.starred.remove(&path);
                if newly {
                    self.prefs.starred.insert(path.clone());
                }
                self.prefs.save();
                if newly && self.prefs.star_copy_enabled {
                    let folder = self.choose_star_folder(false);
                    if !folder.is_empty() {
                        let trim = if self.prefs.trim_enabled.contains(&path) { self.prefs.trim_raw(&path) } else { None };
                        sync::copy_starred(path, folder, trim, scanner::find_ffmpeg(), self.media_tx.clone(), self.egui_ctx.clone());
                    }
                }
            }
            ViewAction::ChooseStarFolder => {
                self.choose_star_folder(true);
            }
            ViewAction::ToggleLike => {
                if !self.prefs.liked.remove(&path) {
                    self.prefs.liked.insert(path);
                }
                self.prefs.save();
            }
            ViewAction::ToggleTrim => {
                // Python `_toggle_trim`: turning trim off forgets the trim range
                if self.prefs.trim_enabled.remove(&path) {
                    self.prefs.remove_trim(&path);
                } else {
                    self.prefs.trim_enabled.insert(path);
                }
                self.prefs.save();
                self.update_trim_mode();
            }
            ViewAction::SetSpeed(s) => {
                if let Ok(p) = &mut self.player {
                    p.set_speed(s);
                }
                if s != 1.0 {
                    self.clip_speed.insert(path, s);
                } else {
                    self.clip_speed.remove(&path);
                }
                self.save_clip_speeds();
            }
            ViewAction::TrimSaved(s, e) => {
                // Python `_apply_trim`
                if s == 0.0 && e == 10000.0 {
                    self.prefs.remove_trim(&path);
                } else {
                    self.prefs.set_trim(&path, s, e);
                }
                self.prefs.save();
            }
        }
    }
}
