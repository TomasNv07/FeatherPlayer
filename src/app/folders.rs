//! Clip folders: loading and auto-refresh, thumbnails, background messages, clip info following renamed clips.

use super::*;

/// Audio track layouts per clip (ffprobe / mpv), so a clip's audio mix can be set up before
/// mpv opens it. Only the Rust app uses this file.
pub(super) fn track_cache_file() -> std::path::PathBuf {
    prefs::data_dir().join("rs_audio_tracks.json")
}

pub(super) fn load_track_cache() -> HashMap<String, Vec<crate::player::audio::Track>> {
    let Ok(text) = std::fs::read_to_string(track_cache_file()) else { return HashMap::new() };
    let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&text) else { return HashMap::new() };
    m.into_iter()
        .filter(|(p, _)| std::path::Path::new(p).exists())
        .filter_map(|(p, v)| {
            let tracks = v
                .as_array()?
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let s = |k: usize| t.get(k).and_then(|x| x.as_str()).unwrap_or("").to_owned();
                    crate::player::audio::Track { id: i as i64 + 1, title: s(0), handler: s(1) }
                })
                .collect();
            Some((p, tracks))
        })
        .collect()
}

pub(super) fn save_track_cache(cache: &HashMap<String, Vec<crate::player::audio::Track>>) {
    let m: serde_json::Map<String, Value> = cache.iter().map(|(p, tr)| (p.clone(), Value::Array(tr.iter().map(|t| serde_json::json!([t.title, t.handler])).collect()))).collect();
    let tmp = track_cache_file().with_extension("json.tmp");
    if std::fs::write(&tmp, Value::Object(m).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, track_cache_file());
    }
}

impl FeatherApp {
    /// Python `_load_folders(self._checked_folders, auto)`: active folder first, scan in the
    /// background. `auto` = silent refresh that keeps the open clip.
    pub(super) fn load_folders(&mut self, auto: bool) {
        let paths: Vec<String> = self.prefs.checked_folders.iter().filter(|p| std::path::Path::new(p).is_dir()).cloned().collect();
        if paths.is_empty() {
            return;
        }
        let active = if paths.contains(&self.prefs.active_folder) { self.prefs.active_folder.clone() } else { paths[0].clone() };
        self.prefs.folder = active.clone();
        let mut ordered = vec![active.clone()];
        ordered.extend(paths.into_iter().filter(|p| *p != active));
        let id = self.scanner.scan(ordered);
        if auto {
            self.auto_scans.insert(id);
        }
    }

    /// Queue thumbnails/durations for the clips that are listed. `new` (clips that appeared since
    /// the last scan) go first; `None` = everything at full speed.
    pub(super) fn load_thumbs(&mut self, new: Option<&HashSet<String>>) {
        let visible: Vec<String> = self.lib.filtered(&self.prefs).into_iter().take(self.lib.visible_count).cloned().collect();
        let todo: Vec<String> = visible.into_iter().filter(|v| !self.grid.thumbs.contains_key(v) || !self.prefs.has_duration(v) || !self.track_cache.contains_key(v)).collect();
        let (prio, rest) = match new {
            Some(n) => todo.into_iter().partition(|v| n.contains(v)),
            None => (todo, Vec::new()),
        };
        let (prefs, cache) = (&self.prefs, &self.track_cache);
        self.scanner.load_thumbs(prio, rest, |p| !prefs.has_duration(p), |p| !cache.contains_key(p));
    }

    /// Python `_folder_watch_tick`: every 3 s look for clips added to / removed from the
    /// folders (in the background), only while the window is shown.
    pub(super) fn folder_watch_tick(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if now < self.watch.next {
            // the repaint for `next` was asked for when it was set; asking again every frame
            // (deadline - now) kept the idle window at ~10 frames/s (found 2026-12-03)
            return;
        }
        self.watch.next = now + Duration::from_secs(3);
        ctx.request_repaint_after(Duration::from_secs(3));
        if !(self.auto_refresh && self.loaded_once && !self.watch.busy) || self.win.hidden || window::is_iconic(self.win.hwnd) {
            return;
        }
        let paths: Vec<String> = self.prefs.checked_folders.iter().filter(|p| std::path::Path::new(p).is_dir()).cloned().collect();
        if paths.is_empty() {
            return;
        }
        self.watch.busy = true;
        let (tx, ctx) = (self.bg_tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let sig = sync::scan_sig(&paths, "").into_iter().map(|(p, size, _)| (p, size)).collect();
            let _ = tx.send(BgMsg::Watch(sig));
            ctx.request_repaint();
        });
    }

    /// Python `_watch_apply`: refresh once the set of clips changed and every new clip has
    /// stopped growing (a recording that is still being written keeps getting bigger).
    pub(super) fn watch_apply(&mut self, sig: Vec<(String, u64)>) {
        self.watch.busy = false;
        let sig: HashMap<String, u64> = sig.into_iter().collect();
        let prev = std::mem::replace(&mut self.watch.prev, sig.clone());
        let cur: std::collections::BTreeSet<String> = sig.keys().cloned().collect();
        let known: std::collections::BTreeSet<String> = self.lib.videos.iter().cloned().collect();
        if cur == known {
            self.watch.last_trigger = None;
            return;
        }
        if cur.difference(&known).any(|p| prev.get(p) != sig.get(p) || sig[p] == 0) {
            return;
        }
        if self.watch.last_trigger.as_ref() == Some(&cur) {
            return; // already refreshed for exactly this state
        }
        self.watch.last_trigger = Some(cur);
        self.load_folders(true);
    }

    /// Python `_refresh_cache_info` (background): thumbnails of the loaded clips.
    pub(super) fn refresh_cache_info(&mut self) {
        self.cache_info = "Calculating\u{2026}".into();
        let videos = self.lib.videos.clone();
        let (tx, ctx) = (self.bg_tx.clone(), self.egui_ctx.clone());
        std::thread::spawn(move || {
            let dir = scanner::cache_dir();
            let files: Vec<u64> = videos.iter().filter_map(|v| scanner::cache_key(v)).filter_map(|k| std::fs::metadata(dir.join(k)).ok()).filter(|m| m.is_file()).map(|m| m.len()).collect();
            let total: u64 = files.iter().sum();
            let n = files.len();
            let txt = if videos.is_empty() {
                "No folder loaded".to_owned()
            } else if n == 0 {
                "No cached thumbnails for the current folder".to_owned()
            } else {
                let size = if total >= 1 << 30 {
                    format!("{:.2} GB", total as f64 / (1u64 << 30) as f64)
                } else if total >= 1 << 20 {
                    format!("{:.1} MB", total as f64 / (1u64 << 20) as f64)
                } else {
                    format!("{} KB", (total / 1024).max(1))
                };
                format!("{n} thumbnail{} \u{2022} {size} for the current folder", if n != 1 { "s" } else { "" })
            };
            let _ = tx.send(BgMsg::CacheInfo(txt, n));
            ctx.request_repaint();
        });
    }

    /// Python `_clear_thumbnail_cache` (after the question): delete them in the background.
    pub(super) fn clear_thumbnail_cache(&mut self) {
        let videos = self.lib.videos.clone();
        let (tx, ctx) = (self.bg_tx.clone(), self.egui_ctx.clone());
        std::thread::spawn(move || {
            let dir = scanner::cache_dir();
            for k in videos.iter().filter_map(|v| scanner::cache_key(v)) {
                let _ = std::fs::remove_file(dir.join(k));
            }
            let _ = tx.send(BgMsg::CacheCleared);
            ctx.request_repaint();
        });
    }

    pub(super) fn handle_bg(&mut self) {
        while let Ok(m) = self.bg_rx.try_recv() {
            match m {
                BgMsg::Watch(sig) => self.watch_apply(sig),
                BgMsg::CacheInfo(t, n) => {
                    self.cache_info = t;
                    self.cache_count = n;
                }
                BgMsg::CacheCleared => {
                    self.grid.thumbs.clear();
                    self.thumbs_dirty = true; // reloaded when Settings closes
                    self.refresh_cache_info();
                }
            }
        }
    }

    pub(super) fn handle_messages(&mut self, ctx: &egui::Context) {
        self.handle_bg();
        while let Ok(m) = self.scanner.rx.try_recv() {
            match m {
                Msg::Scan(r) => {
                    if r.scan_id != self.scanner.current_scan() {
                        continue; // superseded by a newer refresh
                    }
                    let auto = self.auto_scans.remove(&r.scan_id);
                    self.loaded_once = true;
                    self.relink(&r.clips);
                    let new: HashSet<String> = self.lib.apply_scan(r, &mut self.prefs, auto).into_iter().collect();
                    let current: HashSet<&String> = self.lib.videos.iter().collect();
                    self.grid.thumbs.retain(|k, _| current.contains(k));
                    if !auto {
                        self.view.now_playing.clear();
                        self.view.now_playing_mb.clear();
                        self.pb.set_trim_mode(false, None);
                    }
                    self.load_thumbs(Some(&new));
                    self.prefs.save();
                }
                Msg::Thumb(t) => {
                    if let Some(tr) = t.tracks {
                        self.track_cache.insert(t.path.clone(), tr);
                        self.tracks_dirty.get_or_insert_with(Instant::now);
                    }
                    if let Some(d) = &t.dur {
                        if !self.prefs.has_duration(&t.path) {
                            self.prefs.set_duration(&t.path, d);
                            self.dur_dirty.get_or_insert_with(Instant::now);
                        }
                    }
                    if let Some(img) = t.image {
                        let tex = ctx.load_texture(format!("thumb:{}", t.path), img, egui::TextureOptions::LINEAR);
                        self.grid.thumbs.insert(t.path, tex);
                    }
                }
            }
        }
        if let Some(since) = self.dur_dirty {
            if since.elapsed() >= DUR_SAVE_DELAY {
                self.dur_dirty = None;
                self.prefs.save();
            } else {
                ctx.request_repaint_after(DUR_SAVE_DELAY - since.elapsed());
            }
        }
        if let Some(since) = self.tracks_dirty {
            if since.elapsed() >= DUR_SAVE_DELAY {
                self.tracks_dirty = None;
                save_track_cache(&self.track_cache);
            } else {
                ctx.request_repaint_after(DUR_SAVE_DELAY - since.elapsed());
            }
        }
        while let Ok(m) = self.media_rx.try_recv() {
            self.media_message(m);
        }
    }

    /// Clips renamed or moved outside the app keep their info (`relink`), then the index of
    /// clips with info is brought up to date. Runs before each scan result is applied.
    pub(super) fn relink(&mut self, clips: &[scanner::ScannedClip]) {
        let records = self.cloud.records();
        let mut info: HashSet<String> = self.prefs.info_keys().cloned().collect();
        info.extend(self.tracks.clip_keys().cloned());
        info.extend(self.clip_speed.keys().cloned());
        info.extend(self.start_zero.iter().cloned());
        info.extend(records.iter().map(|(p, _)| p.clone()));
        let scanned: HashSet<&str> = clips.iter().map(|c| c.path.as_str()).collect();
        let orphans = relink::orphans(info.iter(), &scanned);
        if !orphans.is_empty() {
            let rec: HashMap<&str, (u64, f64)> = records.iter().filter_map(|(p, k)| Some((p.as_str(), (*k)?))).collect();
            let o: Vec<(String, Option<(u64, f64)>)> = orphans.iter().map(|p| (p.clone(), self.clip_index.get(p).copied().or_else(|| rec.get(p.as_str()).copied()))).collect();
            let cands: Vec<(String, u64, f64)> = clips.iter().filter(|c| !info.contains(&c.path)).map(|c| (c.path.clone(), c.size, c.mtime)).collect();
            let moves = relink::find_moves(&o, &cands);
            if !moves.is_empty() {
                let (mut speeds, mut zero) = (false, false);
                for (old, new) in &moves {
                    self.prefs.rename_clip(old, new);
                    if let Some(v) = self.clip_speed.remove(old) {
                        self.clip_speed.insert(new.clone(), v);
                        speeds = true;
                    }
                    if self.start_zero.remove(old) {
                        self.start_zero.insert(new.clone());
                        zero = true;
                    }
                    if let Some(t) = self.track_cache.remove(old) {
                        self.track_cache.entry(new.clone()).or_insert(t);
                        self.tracks_dirty.get_or_insert_with(Instant::now);
                    }
                    if let Some(k) = self.clip_index.remove(old) {
                        self.clip_index.insert(new.clone(), k);
                    }
                    info.remove(old);
                    info.insert(new.clone());
                }
                if speeds {
                    self.save_clip_speeds();
                }
                if zero {
                    self.save_start_zero();
                }
                self.tracks.rename_clips(&moves);
                self.cloud.rename_clips(&moves);
                self.prefs.save();
            }
        }
        let mut idx: relink::Index = clips.iter().filter(|c| info.contains(&c.path)).map(|c| (c.path.clone(), (c.size, c.mtime))).collect();
        for (p, k) in &self.clip_index {
            if info.contains(p) && !idx.contains_key(p) {
                idx.insert(p.clone(), *k);
            }
        }
        if idx != self.clip_index {
            self.clip_index = idx;
            relink::save_index(&self.clip_index);
        }
    }
}
