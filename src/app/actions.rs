//! Header and media actions: trim, compress, share, delete, and the dialogs.

use super::*;

impl FeatherApp {
    pub(super) fn media_message(&mut self, m: MediaMsg) {
        match m {
            MediaMsg::Flash(t, [r, g, b]) => self.view.flash(t, egui::Color32::from_rgb(r, g, b)),
            MediaMsg::ReleaseFile(path) => {
                if let Ok(p) = &mut self.player {
                    if p.path.as_deref() == Some(path.as_str()) {
                        p.stop();
                    }
                }
                self.release_preload(Some(&path));
            }
            MediaMsg::TrimCopy(new, err) => {
                // Python `_finish_trim_copy`
                self.trim_busy = false;
                match new {
                    Some(n) => {
                        self.view.flash(format!("Saved copy: {}", scanner::basename(&n)), GREEN);
                        self.mark_start_zero(&n);
                        self.load_folders(true);
                    }
                    None => self.view.flash(cut60(&format!("Copy failed: {err}")), RED),
                }
            }
            MediaMsg::TrimCut(path, ok, err) => {
                // Python `_finish_trim_cut`
                self.trim_busy = false;
                if ok {
                    // the trim is now baked in: the whole clip is the trim
                    self.mark_start_zero(&path);
                    self.prefs.remove_trim(&path);
                    self.prefs.trim_enabled.remove(&path);
                    self.prefs.remove_duration(&path);
                    self.grid.thumbs.remove(&path);
                    self.prefs.save();
                    self.view.flash("Trim applied", GREEN);
                    self.cloud.tick_soon(); // replaces its cloud copy now, if it has one
                } else {
                    self.view.flash(cut60(&format!("Trim failed: {err}")), RED);
                }
                if self.lib.current.as_deref() == Some(path.as_str()) {
                    self.update_trim_mode();
                    if let Ok(p) = &mut self.player {
                        p.open_clip(&path, Start::Beginning, None, true, None);
                    }
                    if let Ok(m) = std::fs::metadata(&path) {
                        self.view.now_playing_mb = format!("{:.1} MB", m.len() as f64 / (1024.0 * 1024.0));
                    }
                }
                self.load_folders(true);
            }
            MediaMsg::Progress(f, text) => {
                if let Some((d, _)) = &mut self.compress {
                    d.progress = Some(f);
                    d.status = text;
                    d.status_color = theme::text_muted();
                }
            }
            MediaMsg::CompressedOne(src, ok, dst) => {
                if let (true, Some(dst)) = (ok, &dst) {
                    self.copy_clip_settings(&src, dst);
                }
                if let Some((d, _)) = &mut self.compress {
                    d.done.insert(src, ok);
                }
            }
            MediaMsg::CompressDone(done, skipped, failed, cancelled) => {
                if let Some((d, _)) = &mut self.compress {
                    d.encoding = false;
                    let mb = d.selected.map(|i| crate::ui::dialogs::SIZE_OPTIONS[i].1).unwrap_or(0);
                    let n = d.targets.len();
                    let skip = if skipped > 0 { format!(", {skipped} already under {mb} MB") } else { String::new() };
                    if !cancelled {
                        if !failed.is_empty() {
                            d.status = format!("Done \u{2014} {done}/{n} compressed{skip}, {} failed", failed.len());
                            d.status_color = c("#e0a05f");
                        } else if done == 0 && skipped > 0 {
                            d.status = if n == 1 { format!("Already under {mb} MB \u{2014} nothing to compress") } else { format!("All {n} clips are already under {mb} MB") };
                            d.status_color = c("#FFFFFF");
                        } else {
                            let suffix = if n == 1 { "saved next to the original" } else { "saved next to the originals" };
                            d.status = format!("Done  \u{2022}  {done}/{n} compressed{skip}  \u{2022}  {suffix}");
                            d.status_color = c("#FFFFFF");
                        }
                        d.progress = Some(1.0);
                    }
                }
                if !cancelled {
                    self.load_folders(false);
                    self.lib.selected.clear();
                }
            }
        }
    }

    /// Python `_apply_trim_cut` (the checks and the question).
    pub(super) fn ask_apply_trim(&mut self) {
        let Some(path) = self.lib.current.clone() else { return };
        if self.trim_busy {
            return;
        }
        let rng = self.prefs.trim_raw(&path);
        let has = self.prefs.trim_enabled.contains(&path) && rng.is_some_and(|(s, e)| !(s <= 0.0 && e >= 10000.0));
        if !has {
            self.view.flash("Nothing to trim - move a trim handle first", YELLOW);
            return;
        }
        if scanner::find_ffmpeg().is_none() {
            self.view.flash("ffmpeg not found", RED);
            return;
        }
        let d = ConfirmDialog {
            title: "Apply trim".into(),
            head: "Cut this clip down to the trimmed part?".into(),
            details: vec![scanner::basename(&path).to_owned()],
            note: "Apply trim deletes the parts outside the trim from the file and can't be undone. Save as copy keeps the original clip and makes a new trimmed clip next to it.".into(),
            yes_text: "Apply trim".into(),
            extra2_text: Some("Save as copy".into()),
            extra2_neutral: true,
            check: Some(("Mix the selected audio tracks into one track".into(), std::cell::Cell::new(prefs::read_settings().get_bool("trim_mix_audio", false)))),
            ..Default::default()
        };
        self.confirm_trim = Some((d, path));
    }

    /// `mix`: the audio tracks picked in the ♫ menu (at their volumes) become one track,
    /// like Share; otherwise all tracks are copied. Rust-only setting `trim_mix_audio`.
    pub(super) fn start_trim(&mut self, ctx: &egui::Context, path: String, as_copy: bool, mix: bool) {
        let (Some(range), Some(ff)) = (self.prefs.trim_raw(&path), scanner::find_ffmpeg()) else { return };
        prefs::save_setting("trim_mix_audio", Value::Bool(mix));
        let audio = mix.then(|| self.tracks.export_snapshot(&path));
        self.trim_busy = true;
        self.view.flash(if as_copy { "Saving trimmed copy\u{2026}" } else { "Cutting clip\u{2026}" }, YELLOW);
        media::start_trim(TrimJob { path, range, as_copy, use_gpu: self.trim_gpu, ffmpeg: ff, audio }, self.media_tx.clone(), ctx.clone());
    }

    /// Python `_open_compress_dialog`: the selected clips, else the open one.
    pub(super) fn open_compress(&mut self) {
        let targets: Vec<String> = if !self.lib.selected.is_empty() {
            self.lib.videos.iter().filter(|v| self.lib.selected.contains(*v)).cloned().collect()
        } else if let Some(c) = &self.lib.current {
            vec![c.clone()]
        } else {
            return;
        };
        if let Ok(p) = &mut self.player {
            if p.playing() {
                p.pause();
            }
        }
        let thumb = if targets.len() == 1 { self.grid.thumbs.get(&targets[0]).cloned() } else { None };
        self.compress = Some((CompressDialog::new(targets, thumb), CompressCtl::new()));
    }

    /// Python `_open_share_dialog`: the open clip, cut to the trim slider's range, playback
    /// paused while the dialog is open.
    pub(super) fn open_share(&mut self, ctx: &egui::Context) {
        let Some(src) = self.lib.current.clone() else { return };
        // no ffmpeg: the dialog opens and says "Encoding failed", like Python
        let ff = scanner::find_ffmpeg().unwrap_or_else(|| PathBuf::from("ffmpeg"));
        let Ok(p) = &mut self.player else { return };
        if p.playing() {
            p.pause();
        }
        let dur = p.dur;
        let (s, e) = (self.pb.bar.trim_start, self.pb.bar.trim_end);
        let range = if dur > 0.0 { (s / 10000.0 * dur, e / 10000.0 * dur) } else { (0.0, dur) };
        let snap = self.tracks.export_snapshot(&src);
        let thumb = self.grid.thumbs.get(&src).cloned();
        self.share = Some(ShareDialog::new(ctx, src, range, ff, snap, thumb));
    }

    pub(super) fn header_action(&mut self, ctx: &egui::Context, a: HeaderAction) {
        let pick = || rfd::FileDialog::new().set_title("Select your video folder").pick_folder().map(tk_dir);
        match a {
            HeaderAction::PickFolder => {
                if let Some(path) = pick() {
                    self.lib.visible_count = library::VISIBLE_START;
                    if !self.prefs.saved_folders.contains(&path) {
                        self.prefs.saved_folders.push(path.clone());
                    }
                    self.prefs.checked_folders = vec![path.clone()];
                    self.prefs.active_folder = path;
                    self.prefs.save();
                    self.load_folders(false);
                }
            }
            HeaderAction::AddFolder => {
                if let Some(path) = pick() {
                    if !self.prefs.saved_folders.contains(&path) {
                        self.prefs.saved_folders.push(path.clone());
                    }
                    if !self.prefs.checked_folders.contains(&path) {
                        self.prefs.checked_folders.push(path.clone());
                    }
                    self.prefs.active_folder = path;
                    self.prefs.save();
                    self.load_folders(false);
                }
            }
            HeaderAction::ToggleFolder(p) => {
                let checked = &mut self.prefs.checked_folders;
                if checked.contains(&p) {
                    // the last folder can't be unchecked
                    if checked.len() > 1 {
                        checked.retain(|f| *f != p);
                        self.prefs.active_folder = checked[0].clone();
                    }
                } else {
                    checked.retain(|f| *f != p);
                    checked.insert(0, p.clone());
                    self.prefs.active_folder = p;
                }
                self.prefs.save();
                self.load_folders(false);
            }
            HeaderAction::Refresh => self.load_folders(false),
            HeaderAction::Categorize => self.categorize = Some(CategorizeDialog::new(self.lib.current.as_deref())),
            HeaderAction::ShowInFolder => {
                if let Some(p) = &self.lib.current {
                    // raw_arg: `.arg()` would quote the whole "/select,path" (paths with spaces),
                    // which explorer doesn't understand and opens Documents instead
                    use std::os::windows::process::CommandExt;
                    let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", p.replace('/', "\\"))).spawn();
                }
            }
            HeaderAction::Compress => self.open_compress(),
            HeaderAction::Share => self.open_share(ctx),
            HeaderAction::ApplyTrim => self.ask_apply_trim(),
            HeaderAction::Delete => self.ask_delete(),
            HeaderAction::Settings => {
                if !self.settings_seen {
                    // Python pauses when the page is first built
                    self.settings_seen = true;
                    if let Ok(p) = &mut self.player {
                        if p.playing() {
                            p.pause();
                        }
                    }
                }
                self.settings_open = true;
                self.win.startup_on = window::startup_enabled();
                self.refresh_cache_info();
            }
        }
        let _ = ctx;
    }

    /// Python `_choose_star_folder`: the starred-clips folder, asking for it when none is set
    /// (or it is gone). `force` always asks (right click on the star).
    pub(super) fn choose_star_folder(&mut self, force: bool) -> String {
        let cur = self.prefs.star_copy_folder.clone();
        if !cur.is_empty() && !force {
            if std::path::Path::new(&cur).is_dir() {
                return cur;
            }
            self.view.flash("Folder missing \u{2014} choose it again", RED);
        }
        let mut dlg = rfd::FileDialog::new().set_title("Choose a folder for starred clips");
        if std::path::Path::new(&cur).is_dir() {
            dlg = dlg.set_directory(&cur);
        }
        if let Some(p) = dlg.pick_folder() {
            let path = p.to_string_lossy().into_owned();
            self.prefs.star_copy_folder = path.clone();
            self.prefs.save();
            self.view.flash(format!("Starred clips folder: {}", scanner::basename(&path)), GREEN);
        }
        self.prefs.star_copy_folder.clone()
    }

    /// Python `_delete_selected` (the question).
    pub(super) fn ask_delete(&mut self) {
        let names: Vec<String> = if !self.lib.selected.is_empty() {
            self.lib.selected.iter().cloned().collect()
        } else if let Some(c) = &self.lib.current {
            vec![c.clone()]
        } else {
            self.view.flash("Open or select a clip to delete first", YELLOW);
            return;
        };
        let n = names.len();
        let noun = if n == 1 { "clip" } else { "clips" };
        let total: u64 = names.iter().filter_map(|x| std::fs::metadata(x).ok()).map(|m| m.len()).sum();
        let size_txt = if total >= 1 << 30 { format!("{:.2} GB", total as f64 / (1u64 << 30) as f64) } else { format!("{:.1} MB", total as f64 / (1u64 << 20) as f64) };
        let (head, mut note) = if self.recycle_bin {
            let n_perm = names.iter().filter(|x| !sync::can_recycle(x)).count();
            let note = if n_perm > 0 {
                format!("{n_perm} of them {} on a drive without a Recycle Bin and will be deleted permanently.", if n_perm == 1 { "is" } else { "are" })
            } else {
                "You can restore them from the Recycle Bin.".to_owned()
            };
            (format!("Move {n} {noun} ({size_txt}) to the Recycle Bin?"), note)
        } else {
            (format!("Permanently delete {n} {noun} ({size_txt})?"), "This can't be undone.".to_owned())
        };
        let cloud_map: HashMap<String, Option<String>> = names.iter().map(|x| (x.clone(), self.cloud.copy_of(x))).collect();
        let n_cloud = cloud_map.values().filter(|v| v.is_some()).count();
        if n_cloud > 0 {
            let extra = if n_cloud == n {
                format!("{} a copy in your cloud folder.", if n == 1 { "It also has" } else { "They also have" })
            } else {
                format!("{n_cloud} of them also {} a copy in your cloud folder.", if n_cloud == 1 { "has" } else { "have" })
            };
            note = format!("{note}\n{extra}");
        }
        let d = ConfirmDialog {
            title: "Delete clips".into(),
            head,
            details: names.iter().take(8).map(|x| scanner::basename(x).to_owned()).collect(),
            more: n.saturating_sub(8),
            note,
            yes_text: "Delete".into(),
            extra_text: (n_cloud > 0).then(|| "Delete + from cloud".into()),
            extra2_text: (n_cloud > 0).then(|| "Only from cloud".into()),
            ..Default::default()
        };
        self.confirm_delete = Some((d, names, cloud_map));
    }

    /// Python `_delete_selected` (after the answer) / `_delete_cloud_copies_only`.
    pub(super) fn do_delete(&mut self, choice: Confirm, names: Vec<String>, cloud_map: HashMap<String, Option<String>>) {
        let mut errors = Vec::new();
        if choice == Confirm::Extra2 {
            let mut done = 0;
            for path in &names {
                let Some(Some(target)) = cloud_map.get(path) else { continue };
                match std::fs::remove_file(target) {
                    Ok(()) => {
                        self.cloud.mark_removed(path);
                        done += 1;
                    }
                    Err(e) => errors.push(format!("{} (cloud copy): {e}", scanner::basename(path))),
                }
            }
            self.lib.selected.clear();
            if errors.is_empty() {
                self.view.flash(format!("Removed {done} cloud cop{}", if done == 1 { "y" } else { "ies" }), GREEN);
            } else {
                self.error_dialog = Some(error_dialog("Some cloud copies couldn't be deleted.", errors));
            }
            self.load_folders(false);
            return;
        }
        let with_cloud = choice == Confirm::Extra;
        // mpv keeps the open clip locked: let go of it before deleting
        if let (Ok(p), Some(cur)) = (&mut self.player, &self.lib.current) {
            if names.contains(cur) {
                p.close();
                std::thread::sleep(Duration::from_millis(400));
            }
        }
        // the preloaded clip is locked too
        if self.standby.as_ref().and_then(|s| s.path.as_ref()).is_some_and(|sp| names.contains(sp)) {
            self.release_preload(None);
            std::thread::sleep(Duration::from_millis(200));
        }
        for path in &names {
            // the thumbnail name depends on size/date: work it out before the file goes
            let thumb = scanner::cache_key(path).map(|k| scanner::cache_dir().join(k));
            let res = if self.recycle_bin && sync::can_recycle(path) {
                if sync::recycle_file(path) { Ok(()) } else { Err("could not move it to the Recycle Bin".to_owned()) }
            } else {
                std::fs::remove_file(path).map_err(|e| e.to_string())
            };
            if let Err(e) = res {
                errors.push(format!("{}: {e}", scanner::basename(path)));
                continue;
            }
            if let Some(t) = thumb {
                let _ = std::fs::remove_file(t);
            }
            if let (true, Some(Some(target))) = (with_cloud, cloud_map.get(path)) {
                match std::fs::remove_file(target) {
                    Ok(()) => self.cloud.forget(path),
                    Err(e) => errors.push(format!("{} (cloud copy): {e}", scanner::basename(path))),
                }
            }
        }
        self.lib.selected.clear();
        if !errors.is_empty() {
            self.error_dialog = Some(error_dialog("Some clips couldn't be deleted.", errors));
        }
        self.load_folders(false);
    }

    pub(super) fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(d) = &mut self.rename {
            if !d.show(ctx, &mut self.prefs, &mut self.lib) {
                self.rename = None;
            }
        }
        if let Some(d) = &mut self.categorize {
            let (open, changed) = d.show(ctx, &mut self.prefs, &mut self.lib);
            if changed {
                self.load_thumbs(None);
            }
            if !open {
                self.categorize = None;
            }
        }
        if let Some((d, path)) = &self.confirm_trim {
            if let Some(choice) = d.show(ctx) {
                let path = path.clone();
                let mix = d.check.as_ref().is_some_and(|(_, on)| on.get());
                self.confirm_trim = None;
                match choice {
                    Confirm::Yes => self.start_trim(ctx, path, false, mix),
                    Confirm::Extra2 => self.start_trim(ctx, path, true, mix),
                    Confirm::Extra | Confirm::No => {}
                }
            }
        }
        if let Some((d, _, _)) = &self.confirm_delete {
            if let Some(choice) = d.show(ctx) {
                let (_, names, map) = self.confirm_delete.take().unwrap();
                if choice != Confirm::No {
                    self.do_delete(choice, names, map);
                }
            }
        }
        if let Some(d) = &self.confirm_cloud_delete {
            if let Some(choice) = d.show(ctx) {
                self.confirm_cloud_delete = None;
                if choice == Confirm::Yes {
                    self.cloud.delete_all();
                }
            }
        }
        if let Some(d) = &mut self.share {
            if !d.show(ctx) {
                self.share = None;
            }
        }
        if let Some(d) = &self.confirm_cache {
            if let Some(choice) = d.show(ctx) {
                self.confirm_cache = None;
                if choice == Confirm::Yes {
                    self.clear_thumbnail_cache();
                }
            }
        }
        if let Some(d) = &self.error_dialog {
            if d.show(ctx).is_some() {
                self.error_dialog = None;
            }
        }
        if let Some((d, ctl)) = &mut self.compress {
            match d.show(ctx) {
                Some(CompressAction::Start(mb)) => match scanner::find_ffmpeg() {
                    Some(ff) => {
                        d.encoding = true;
                        d.progress = Some(0.0);
                        media::start_compress(d.targets.clone(), mb, ff, ctl.clone(), self.media_tx.clone(), ctx.clone());
                    }
                    None => {
                        d.status = "ffmpeg not found".into();
                        d.status_color = RED;
                    }
                },
                Some(CompressAction::Close) => {
                    ctl.cancel();
                    self.compress = None;
                }
                None => {}
            }
        }
    }
}
