//! Settings page actions.

use super::*;

impl FeatherApp {
    pub(super) fn settings_action(&mut self, ctx: &egui::Context, a: SettingsAction) {
        match a {
            SettingsAction::Update => {
                if matches!(self.updater.info().phase, crate::update::Phase::Ready(_)) {
                    self.restart_for_update(); // downloaded earlier, "Later" was chosen
                } else {
                    self.update_popup = true;
                    self.updater.download(ctx);
                }
            }
            SettingsAction::Close => {
                self.settings_open = false;
                if std::mem::take(&mut self.thumbs_dirty) {
                    self.load_thumbs(None);
                }
            }
            SettingsAction::Theme(name) => {
                theme::switch_theme(ctx, &name);
                window::apply_dark_frame(self.win.hwnd, theme::bg());
            }
            SettingsAction::Accent(color) => {
                theme::set_custom_accent(ctx, &theme::active_name(), color.as_deref());
                window::apply_dark_frame(self.win.hwnd, theme::bg());
            }
            SettingsAction::AutoRefresh(on) => {
                // Python `_on_auto_refresh_toggle`
                self.auto_refresh = on;
                prefs::save_setting("auto_refresh", Value::Bool(on));
                self.watch.last_trigger = None;
            }
            SettingsAction::SeeMore(dir) => {
                // Python `_change_see_more`: nearest step, then one up / down
                let cur = self.lib.see_more_step as i64;
                let i = (0..SEE_MORE_STEPS.len()).min_by_key(|k| (SEE_MORE_STEPS[*k] as i64 - cur).abs()).unwrap_or(1) as i32;
                let i = (i + dir).clamp(0, SEE_MORE_STEPS.len() as i32 - 1) as usize;
                self.lib.see_more_step = SEE_MORE_STEPS[i];
                prefs::save_setting("see_more_step", Value::from(SEE_MORE_STEPS[i]));
            }
            SettingsAction::ClearCache => {
                if !self.lib.videos.is_empty() && self.cache_count > 0 {
                    self.confirm_cache = Some(ConfirmDialog {
                        title: "Clear thumbnail cache".into(),
                        head: format!("Are you sure you want to delete the cached thumbnails for the {} clips in the current folder?", self.lib.videos.len()),
                        note: "They're recreated automatically the next time they're needed. Your clips aren't touched.".into(),
                        yes_text: "Clear".into(),
                        ..Default::default()
                    });
                }
            }
            SettingsAction::StarCopy(on) => {
                self.prefs.star_copy_enabled = on;
                self.prefs.save();
            }
            SettingsAction::ChooseStarFolder => {
                let mut dlg = rfd::FileDialog::new().set_title("Choose a folder for starred clips");
                if std::path::Path::new(&self.prefs.star_copy_folder).is_dir() {
                    dlg = dlg.set_directory(&self.prefs.star_copy_folder);
                }
                if let Some(p) = dlg.pick_folder() {
                    self.prefs.star_copy_folder = p.to_string_lossy().into_owned();
                    self.prefs.save();
                }
            }
            SettingsAction::CloudToggle(on) => {
                // turning it on needs a folder first
                if on && !std::path::Path::new(&self.cloud.folder).is_dir() && !self.choose_cloud_folder() {
                    return;
                }
                self.cloud.set_enabled(on);
            }
            SettingsAction::ChooseCloudFolder => {
                self.choose_cloud_folder();
            }
            SettingsAction::CloudMode(m) => self.cloud.set_mode(m),
            SettingsAction::CloudShareInfo(on) => self.cloud.set_share_info(on),
            SettingsAction::LanToggle(on) => self.lan.set_enabled(on),
            SettingsAction::LanNewCode => self.lan.new_code(),
            SettingsAction::CloudGame(k) => self.cloud.pick_game(&k),
            SettingsAction::CloudSync => {
                let folders = self.prefs.checked_folders.clone();
                let (prefs, lib) = (&self.prefs, &self.lib);
                if !self.cloud.sync_now(&folders, &prefs.keyword_groups, || clip_meta(prefs, lib)) && self.choose_cloud_folder() {
                    let (prefs, lib) = (&self.prefs, &self.lib);
                    self.cloud.sync_now(&folders, &prefs.keyword_groups, || clip_meta(prefs, lib));
                }
            }
            SettingsAction::CloudDeleteAll => match self.cloud.count_cloud_clips() {
                Err(e) => self.cloud.set_status(&e, true),
                Ok(0) => self.cloud.set_status("No clips in the cloud folder", true),
                Ok(n) => {
                    self.confirm_cloud_delete = Some(ConfirmDialog {
                        title: "Delete cloud clips".into(),
                        head: format!("Delete all {n} clip{} in the cloud folder?", if n == 1 { "" } else { "s" }),
                        note: "Your original clips are not touched. This can't be undone.".into(),
                        ..Default::default()
                    });
                }
            },
            SettingsAction::Loop(on) => {
                self.pb.loop_clip = on;
                prefs::save_setting("loop_clip", Value::Bool(on));
            }
            SettingsAction::StartAlways(on) => {
                self.start_always = on;
                prefs::save_setting("always_start_beginning", Value::Bool(on));
            }
            SettingsAction::TrimGpu(on) => {
                self.trim_gpu = on;
                prefs::save_setting("trim_use_gpu", Value::Bool(on));
            }
            SettingsAction::RecycleBin(on) => {
                self.recycle_bin = on;
                prefs::save_setting("recycle_bin", Value::Bool(on));
            }
            SettingsAction::RememberSize(on) => {
                // Python `_on_remember_size_toggle`
                self.win.remember_size = on;
                prefs::save_setting("remember_window_size", Value::Bool(on));
                if on {
                    self.win.size_ready_at = Some(Instant::now());
                    self.save_window_size(ctx);
                }
            }
            SettingsAction::CloseToTray(on) => {
                self.win.close_to_tray = on;
                prefs::save_setting("close_to_tray", Value::Bool(on));
            }
            SettingsAction::AudioEnabled(on) => {
                self.tracks.set_enabled(on);
                if !on {
                    self.view.close_audio_menu();
                }
            }
            SettingsAction::DefaultTrack(n) => self.tracks.default_tick(n),
            SettingsAction::DefaultVol(n, v, fin) => {
                if let (Some(items), Ok(p)) = (self.tracks.default_vol(n, v, fin), &mut self.player) {
                    p.apply_tracks(&items);
                }
            }
            SettingsAction::StartWithWindows(on) => {
                // Python `_on_startup_toggle`: if the registry can't be written the switch
                // shows the real state again
                window::set_startup(on);
                self.win.startup_on = window::startup_enabled();
            }
        }
    }

    /// Python `_choose_cloud_folder`. False if cancelled.
    pub(super) fn choose_cloud_folder(&mut self) -> bool {
        let mut dlg = rfd::FileDialog::new().set_title("Choose your cloud folder (e.g. Google Drive)");
        if std::path::Path::new(&self.cloud.folder).is_dir() {
            dlg = dlg.set_directory(&self.cloud.folder);
        }
        match dlg.pick_folder() {
            Some(p) => {
                self.cloud.set_folder(p.to_string_lossy().into_owned());
                true
            }
            None => false,
        }
    }
}
