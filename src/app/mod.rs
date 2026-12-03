//! App shell: owns the player, prefs, clip library, scanner and the views.

use crate::library::{self, Library};
use crate::media::{self, CompressCtl, MediaMsg, TrimJob};
use crate::playback::Playback;
use crate::player::{Player, Start};
use crate::prefs::{self, JsonGet, Prefs};
use crate::relink;
use crate::scanner::{self, Msg, Scanner};
use crate::sync::{self, ClipMeta, Cloud};
use crate::theme::{self, c};
use crate::ui::clip_grid::{Badges, ClipGrid, GridAction};
use crate::ui::dialogs::{CategorizeDialog, CompressAction, CompressDialog, Confirm, ConfirmDialog, RenameDialog, ShareDialog};
use crate::ui::header::{Header, HeaderAction};
use crate::ui::player_view::{ClipState, PlayerView, ViewAction, SPEEDS};
use crate::ui::settings::{SettingsAction, SettingsPage, SettingsValues};
use crate::tray::{Tray, TrayMsg};
use crate::ui::titlebar::{self, TitleAction, TitleBar};
use crate::window;
use crate::tracks::AudioTracks;
use eframe::{egui, glow};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

mod actions;
mod folders;
mod playing;
mod settings;
mod win;

use folders::load_track_cache;

/// Python `_SEE_MORE` choices for "Load more".
const SEE_MORE_STEPS: [usize; 6] = [25, 50, 100, 200, 500, 1000];
/// New durations are written to prefs at most this often (Python saved after every single one).
const DUR_SAVE_DELAY: Duration = Duration::from_secs(2);

const GREEN: egui::Color32 = egui::Color32::from_rgb(0x7e, 0xc9, 0x7e);
const YELLOW: egui::Color32 = egui::Color32::from_rgb(0xc8, 0xc8, 0x64);
const RED: egui::Color32 = egui::Color32::from_rgb(0xe0, 0x55, 0x55);

pub struct FeatherApp {
    player: Result<Player, String>,
    /// Second mpv instance that preloads the clip under the mouse (paused at its start point,
    /// tracks applied); clicking that clip swaps it in, so it shows at once.
    standby: Option<Player>,
    /// What the standby player was opened with: (clip, start point).
    preload: Option<(String, Start)>,
    /// Clip card under the mouse and since when.
    hover: Option<(String, Instant)>,
    /// Audio track layout of every clip mpv has opened (this session), so its audio graph can
    /// be set up before the file opens next time.
    track_cache: HashMap<String, Vec<crate::player::audio::Track>>,
    /// Video area size in pixels (off-screen renders use it, so a swap needs no re-allocate).
    video_px: (i32, i32),
    /// Last frame's fullscreen state (square window corners while fullscreen).
    was_fullscreen: bool,
    /// Fullscreen: the clip list is slid in from the right edge.
    fs_sidebar: bool,
    /// `track_cache` has new entries to save (at most every 2 s).
    tracks_dirty: Option<Instant>,
    pb: Playback,
    prefs: Prefs,
    lib: Library,
    scanner: Scanner,
    view: PlayerView,
    grid: ClipGrid,
    header: Header,
    /// Audio tracks editor (Python `_at_*`).
    tracks: AudioTracks,
    start_always: bool,
    start_zero: HashSet<String>,
    /// Saved playback speed per clip (settings `clip_speeds`), 1x clips are not listed.
    clip_speed: HashMap<String, f64>,
    /// Size + mtime of clips that have info, to follow them when renamed (`relink`).
    clip_index: relink::Index,
    trim_gpu: bool,
    dur_dirty: Option<Instant>,
    /// Scan ids started as silent refreshes (keep the open clip).
    auto_scans: HashSet<u64>,
    rename: Option<RenameDialog>,
    categorize: Option<CategorizeDialog>,
    /// "Apply trim" confirmation for this clip path.
    confirm_trim: Option<(ConfirmDialog, String)>,
    trim_busy: bool,
    compress: Option<(CompressDialog, CompressCtl)>,
    media_tx: Sender<MediaMsg>,
    media_rx: Receiver<MediaMsg>,
    egui_ctx: egui::Context,
    cloud: Cloud,
    lan: crate::lan::Lan,
    /// Update check (once at start) + download.
    updater: crate::update::Updater,
    /// The update window (progress bar) is open.
    update_popup: bool,
    /// "Restart now" was clicked: the window is hidden while the installer runs.
    update_restarting: bool,
    settings: SettingsPage,
    settings_open: bool,
    settings_seen: bool,
    recycle_bin: bool,
    /// Delete question: (dialog, clips, clip -> its cloud copy).
    confirm_delete: Option<(ConfirmDialog, Vec<String>, HashMap<String, Option<String>>)>,
    confirm_cloud_delete: Option<ConfirmDialog>,
    error_dialog: Option<ConfirmDialog>,
    win: Win,
    /// Settings `auto_refresh` (Python `_folder_watch_tick`).
    auto_refresh: bool,
    /// A folder scan has finished at least once (Python `_loaded_once`).
    loaded_once: bool,
    watch: Watch,
    bg_tx: Sender<BgMsg>,
    bg_rx: Receiver<BgMsg>,
    /// Settings "Thumbnail cache" line and how many files it counted.
    cache_info: String,
    cache_count: usize,
    confirm_cache: Option<ConfirmDialog>,
    share: Option<ShareDialog>,
    fit: Fit,
    /// Thumbnails were cleared: reload them when Settings closes (Python `_thumbs_dirty`).
    thumbs_dirty: bool,
}

/// egui id of the clip sidebar (its width lives in egui's panel state).
const CLIPS_PANEL: &str = "clips";
/// Python `SIDEBAR_MAX_W` and the pane minimums (left 400, sidebar 220).
const SIDEBAR_MAX_W: f32 = 440.0;
const LEFT_MIN: f32 = 400.0;
/// Owner 2026-11-28: 300 (Python 220), narrower squeezed the pills and the card date row.
const RIGHT_MIN: f32 = 300.0;

/// Python `_sync_sash_16_9` / `_fit_video_16_9` state.
struct Fit {
    start: Instant,
    startup_done: bool,
    /// Window size the sidebar was last fitted for (Python `_sash_last_state`).
    last_state: Option<egui::Vec2>,
    /// A new window size and since when it has been stable (fitted once it settles, like
    /// Python fits once the window edge is released).
    pending: Option<(egui::Vec2, Instant)>,
    /// Sidebar width to force for one frame.
    sidebar_w: Option<f32>,
}

/// Results from background threads.
enum BgMsg {
    /// Folder watch scan: (path, size) of every clip file.
    Watch(Vec<(String, u64)>),
    /// Cache info text + file count.
    CacheInfo(String, usize),
    CacheCleared,
}

/// Python `_folder_watch_tick` / `_watch_apply` state.
struct Watch {
    next: Instant,
    busy: bool,
    prev: HashMap<String, u64>,
    last_trigger: Option<std::collections::BTreeSet<String>>,
}

/// Main-window state (step 8): title bar, tray, close/quit, remembered size.
struct Win {
    hwnd: windows_sys::Win32::Foundation::HWND,
    titlebar: TitleBar,
    tray: Tray,
    restore_rx: Receiver<()>,
    /// Hidden in the tray (Python `_hidden_to_tray`).
    hidden: bool,
    /// Quitting for real: let the close through.
    quitting: bool,
    close_to_tray: bool,
    remember_size: bool,
    startup_on: bool,
    /// settings `window`: (w, h, max).
    saved: Option<(i64, i64, bool)>,
    /// The saved size is applied on the first frame; until then (and 800 ms after) nothing is
    /// written, so the saved size isn't overwritten before it was restored.
    restore_pending: bool,
    size_ready_at: Option<Instant>,
    last_rect: Option<(i32, i32, i32, i32)>,
    size_save_due: Option<Instant>,
    /// eframe shows the window after its first frame whatever the builder said: a --minimized`r
    /// start hides it again for a few frames.
    rehide_frames: u8,
}

impl Win {
    fn size_ready(&self) -> bool {
        self.size_ready_at.is_some_and(|t| Instant::now() >= t)
    }
}

/// Folder from a dialog, written like Tk's askdirectory ("D:/Clips"), since folder
/// strings are part of every clip path key in prefs.
fn tk_dir(p: PathBuf) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Play these track items unless they are already what the player has (set up before the
/// file opened, or by the preload). None = mpv's first track at 100 %.
fn apply_if_changed(p: &mut Player, items: Option<Vec<(i64, f64)>>) {
    if items == p.applied {
        return;
    }
    match items {
        Some(i) => p.apply_tracks(&i),
        None => {
            if let Some(first) = p.tracks.first().map(|t| t.id) {
                p.apply_tracks(&[(first, 1.0)]);
            }
            p.applied = None;
        }
    }
}

impl FeatherApp {
    pub fn new(cc: &eframe::CreationContext<'_>, lib: Option<PathBuf>, file: Option<String>, minimized: bool) -> Self {
        theme::apply(&cc.egui_ctx);
        let hwnd = window::hwnd_of(cc);
        cc.egui_ctx.request_repaint_after(Duration::from_secs(4)); // first folder check (`folder_watch_tick`)
        window::apply_dark_frame(hwnd, theme::bg());
        // winit has registered for raw mouse input by now; moving the mouse starved the redraws
        window::stop_raw_mouse_input();
        // quit properly when the updater's installer (or Windows shutdown) asks us to close
        window::watch_session_end(hwnd, cc.egui_ctx.clone());
        let (restore_tx, restore_rx) = std::sync::mpsc::channel();
        window::start_restore_listener(restore_tx, cc.egui_ctx.clone());
        let prefs = Prefs::load();
        let st = prefs::read_settings();
        // default 100 (owner's change 2026-11-27; Python 50)
        let step = st.get_i64("see_more_step", 100);
        let step = SEE_MORE_STEPS.iter().copied().find(|s| *s as i64 == step).unwrap_or(100);
        let clip_speed = st
            .get("clip_speeds")
            .and_then(|v| v.as_object())
            .map(|m| m.iter().filter_map(|(k, v)| v.as_f64().filter(|s| SPEEDS.contains(s) && *s != 1.0).map(|s| (k.clone(), s))).collect())
            .unwrap_or_default();
        let standby = Player::start(cc, lib.clone(), prefs.volume as f64).ok();
        let mut player = Player::start(cc, lib, prefs.volume as f64);
        let mut view = PlayerView::default();
        if let (Ok(p), Some(f)) = (&mut player, file) {
            p.open(&f);
            view.now_playing = scanner::basename(&f).to_owned();
        }
        let (media_tx, media_rx) = std::sync::mpsc::channel();
        let (bg_tx, bg_rx) = std::sync::mpsc::channel();
        let mut app = FeatherApp {
            player,
            standby,
            preload: None,
            hover: None,
            track_cache: load_track_cache(),
            video_px: (1280, 720),
            was_fullscreen: false,
            fs_sidebar: false,
            tracks_dirty: None,
            pb: Playback::new(st.get_bool("loop_clip", false)),
            lib: Library::new(step),
            scanner: Scanner::new(cc.egui_ctx.clone()),
            view,
            grid: ClipGrid::default(),
            header: Header::default(),
            tracks: AudioTracks::load(&st),
            start_always: st.get_bool("always_start_beginning", false),
            start_zero: st.get_str_list("start_from_beginning_clips").into_iter().collect(),
            clip_speed,
            clip_index: relink::load_index(),
            trim_gpu: st.get_bool("trim_use_gpu", true),
            dur_dirty: None,
            auto_scans: HashSet::new(),
            rename: None,
            categorize: None,
            confirm_trim: None,
            trim_busy: false,
            compress: None,
            media_tx,
            media_rx,
            egui_ctx: cc.egui_ctx.clone(),
            cloud: Cloud::new(cc.egui_ctx.clone()),
            lan: crate::lan::Lan::new(cc.egui_ctx.clone()),
            updater: crate::update::Updater::start(cc.egui_ctx.clone()),
            update_popup: false,
            update_restarting: false,
            settings: SettingsPage::default(),
            settings_open: false,
            settings_seen: false,
            recycle_bin: st.get_bool("recycle_bin", true),
            confirm_delete: None,
            confirm_cloud_delete: None,
            error_dialog: None,
            prefs,
            auto_refresh: st.get_bool("auto_refresh", true),
            loaded_once: false,
            // Python: first check 4 s after start, then every 3 s
            watch: Watch { next: Instant::now() + Duration::from_secs(4), busy: false, prev: HashMap::new(), last_trigger: None },
            bg_tx,
            bg_rx,
            cache_info: "Calculating\u{2026}".into(),
            cache_count: 0,
            confirm_cache: None,
            share: None,
            fit: Fit {
                start: Instant::now(),
                startup_done: false,
                last_state: None,
                pending: None,
                sidebar_w: None,
            },
            thumbs_dirty: false,
            win: Win {
                hwnd,
                titlebar: TitleBar::default(),
                tray: Tray::new(cc.egui_ctx.clone()),
                restore_rx,
                hidden: false,
                quitting: false,
                close_to_tray: st.get_bool("close_to_tray", false),
                remember_size: st.get_bool("remember_window_size", true),
                startup_on: window::startup_enabled(),
                saved: saved_window(&st),
                restore_pending: true,
                size_ready_at: None,
                last_rect: None,
                size_save_due: None,
                rehide_frames: 0,
            },
        };
        app.load_folders(false);
        if minimized {
            // Python `_start_hidden` (Start with Windows): straight to the tray
            app.win.hidden = true;
            app.win.rehide_frames = 3;
            if !app.win.tray.show() {
                app.win.hidden = false;
                cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
        }
        app
    }

}

/// Python `_dark_dialog(kind="error")` for failed deletions.
fn error_dialog(head: &str, errors: Vec<String>) -> ConfirmDialog {
    ConfirmDialog {
        title: "Some deletions failed".into(),
        head: head.into(),
        more: errors.len().saturating_sub(8),
        details: errors.into_iter().take(8).collect(),
        error: true,
        ..Default::default()
    }
}

/// settings `window` = {"w", "h", "max"}; only used when w and h are set (Python `_saved_win`).
fn saved_window(st: &serde_json::Map<String, Value>) -> Option<(i64, i64, bool)> {
    let w = st.get("window")?.as_object()?;
    let num = |k: &str| w.get(k).and_then(|v| v.as_f64()).map(|f| f as i64).filter(|n| *n != 0);
    Some((num("w")?, num("h")?, w.get("max").and_then(|v| v.as_bool()).unwrap_or(false)))
}

/// Python `f"..."[:60]`.
fn cut60(s: &str) -> String {
    s.chars().take(60).collect()
}

impl eframe::App for FeatherApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        // players that aren't on screen still have to render when mpv asks (else libmpv waits
        // 200 ms per frame): the preloading one, and the open one while its clip loads
        if let Some(gl) = frame.gl() {
            let (w, h) = self.video_px;
            if let Some(sb) = &self.standby {
                sb.render_offscreen(gl, w, h);
            }
            if let Ok(p) = &self.player {
                if !p.loaded {
                    p.render_offscreen(gl, w, h);
                }
            }
        }
        self.window_tick(ctx);
        self.handle_messages(ctx);
        if self.win.hidden {
            if self.win.rehide_frames > 0 {
                // eframe shows the window after frame 1 (and winit re-applies its own styles
                // then), so `--minimized` hides it again for a few frames
                self.win.rehide_frames -= 1;
                window::hide_to_tray(self.win.hwnd);
                ctx.request_repaint();
            } else if !window::is_iconic(self.win.hwnd) {
                // restored from outside (a second launch's ShowWindow nudge without the
                // restore port): leave the tray properly
                self.show_window(ctx);
                return;
            }
            // in the tray: no UI, but cloud sync keeps running (Python `_cloud_tick`)
            if let Ok(p) = &mut self.player {
                p.poll();
            }
            let (prefs, lib) = (&self.prefs, &self.lib);
            self.cloud.tick(&prefs.checked_folders, &prefs.keyword_groups, || clip_meta(prefs, lib));
            let cloud = &self.cloud;
            self.lan.tick(|| cloud.lan_input(&prefs.checked_folders, &prefs.keyword_groups, clip_meta(prefs, lib)));
            ctx.request_repaint_after(Duration::from_secs(5));
            return;
        }
        // title bar first so it spans the whole width; gone in fullscreen
        let fullscreen = window::is_fullscreen(); // our own fullscreen, see window::set_fullscreen
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if fullscreen {
            window::fullscreen_focus(ctx.input(|i| i.viewport().focused.unwrap_or(true)));
        }
        if !fullscreen {
            match self.win.titlebar.show(ctx, maximized) {
                Some(TitleAction::Minimize) => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                Some(TitleAction::ToggleMaximize) => ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized)),
                Some(TitleAction::Close) => self.on_close(ctx),
                None => {}
            }
            if !maximized {
                titlebar::resize_edges(ctx);
            }
        }
        let p = match &mut self.player {
            Ok(p) => p,
            Err(e) => {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.heading("Could not start mpv");
                    ui.add_space(8.0);
                    ui.add(egui::TextEdit::multiline(&mut e.as_str()).desired_width(f32::INFINITY).desired_rows(12));
                    if ui.button("Copy error").clicked() {
                        ctx.copy_text(e.clone());
                    }
                });
                return;
            }
        };
        p.poll();
        if p.tracks_new {
            // Python _on_track_list_changed: the clip's tracks are known, play the chosen ones
            p.tracks_new = false;
            let path = p.path.clone();
            if let Some(path) = &path {
                if self.track_cache.insert(path.clone(), p.tracks.clone()).is_none() {
                    self.tracks_dirty.get_or_insert_with(Instant::now);
                }
            }
            let items = self.tracks.on_tracks(path.as_deref(), &p.tracks);
            apply_if_changed(p, items);
            p.tracks_handled = true;
        }
        // a clip opens paused and starts once its tracks are set up
        p.autoplay_tick();
        self.pb.tick(p);
        // cloud sync every 5 s, also while the settings page is open
        let (prefs, lib) = (&self.prefs, &self.lib);
        self.cloud.tick(&prefs.checked_folders, &prefs.keyword_groups, || clip_meta(prefs, lib));
        let cloud = &self.cloud;
        self.lan.tick(|| cloud.lan_input(&prefs.checked_folders, &prefs.keyword_groups, clip_meta(prefs, lib)));
        ctx.request_repaint_after(Duration::from_secs(5));
        self.folder_watch_tick(ctx);

        // in-app update (owner 2026-11-28): downloaded -> "Restart now" in the update window;
        // that hides the app and runs the installer, which closes us (window::quit_requested)
        // right before it replaces the files and then starts the new version, so it looks like
        // a plain restart
        use crate::update::Phase;
        let update = self.updater.info();
        if update.phase == Phase::Installing {
            self.updater.check_installer();
            ctx.request_repaint_after(Duration::from_millis(300));
        }
        if self.update_restarting && matches!(update.phase, Phase::Error(_)) {
            // the install failed: show the window again, with the error
            self.update_restarting = false;
            self.update_popup = true;
            window::restore_from_tray(self.win.hwnd);
        }
        if self.update_popup {
            match crate::ui::dialogs::update_window(ctx, &update) {
                Some(crate::ui::dialogs::UpdateAct::Cancel) => self.updater.cancel(),
                Some(crate::ui::dialogs::UpdateAct::Retry) => self.updater.download(ctx),
                Some(crate::ui::dialogs::UpdateAct::Restart) => self.restart_for_update(),
                Some(crate::ui::dialogs::UpdateAct::Close) => self.update_popup = false,
                None => {}
            }
            if update.phase == Phase::Available {
                self.update_popup = false; // cancelled
            }
        }
        let update_badge = update.available();

        if self.settings_open {
            let star_folder = self.prefs.star_copy_folder.clone();
            let v = SettingsValues {
                star_copy: self.prefs.star_copy_enabled,
                star_folder: &star_folder,
                loop_clip: self.pb.loop_clip,
                start_always: self.start_always,
                trim_gpu: self.trim_gpu,
                recycle_bin: self.recycle_bin,
                remember_size: self.win.remember_size,
                close_to_tray: self.win.close_to_tray,
                start_with_windows: self.win.startup_on,
                audio: &self.tracks,
                auto_refresh: self.auto_refresh,
                see_more_step: self.lib.see_more_step,
                cache_info: &self.cache_info,
                update: &update,
            };
            let acts = self.settings.show(ctx, &v, &self.cloud, &self.lan, &self.lib);
            for a in acts {
                self.settings_action(ctx, a);
            }
            self.dialogs(ctx);
            return;
        }
        let p = self.player.as_mut().unwrap();
        if let Some(step) = self.view.input(ctx, p, &mut self.pb) {
            self.nav_clip(step);
        }

        // Python `_enter_fullscreen`: everything except the video leaves the layout
        let mut grid_acts = Vec::new();
        let mut header_acts = Vec::new();
        let mut view_acts = Vec::new();
        self.grid.hovered = None; // set again by the clip list when it is shown
        if !fullscreen {
            // right: clip list (declared first so the header only spans the left side)
            let badges = Badges { audio: &self.tracks.badges };
            let mut panel = egui::SidePanel::right(CLIPS_PANEL).resizable(true).default_width(300.0).width_range(RIGHT_MIN..=SIDEBAR_MAX_W);
            if let Some(w) = self.fit.sidebar_w.take() {
                panel = panel.exact_width(w); // 16:9 fit: this frame only, then resizable again
            }
            panel
                .frame(egui::Frame::new().fill(theme::sidebar_bg()).stroke(egui::Stroke::new(1.0_f32, theme::c("#242444"))))
                .show_separator_line(false)
                .show(ctx, |ui| grid_acts = self.grid.show(ui, &mut self.lib, &self.prefs, &badges));

            let trim_mode = self.pb.trim_mode && self.lib.current.is_some();
            egui::TopBottomPanel::top("header")
                .frame(egui::Frame::new().fill(theme::bg()).inner_margin(egui::Margin::symmetric(16, 10)))
                .show_separator_line(false)
                .show(ctx, |ui| header_acts = self.header.show(ui, &self.lib, &self.prefs, trim_mode, update_badge));

            let clip = match &self.lib.current {
                Some(path) => ClipState {
                    open: true,
                    starred: self.prefs.starred.contains(path),
                    liked: self.prefs.liked.contains(path),
                    trimmed: self.prefs.trim_enabled.contains(path),
                },
                None => ClipState::default(),
            };
            let p = self.player.as_mut().unwrap();
            view_acts = self.view.controls(ctx, p, &mut self.pb, &clip, &self.tracks);
        }
        let p = self.player.as_mut().unwrap();
        self.view.no_folder = self.prefs.folder.is_empty() && self.prefs.checked_folders.is_empty() && self.lib.videos.is_empty();
        let video = self.view.video(ctx, p, &mut self.pb);
        if fullscreen {
            view_acts = self.view.fullscreen_overlay(ctx, p, &mut self.pb, video);
            grid_acts = self.fullscreen_sidebar(ctx);
        } else {
            self.fs_sidebar = false;
        }
        if self.was_fullscreen != fullscreen {
            self.was_fullscreen = fullscreen;
            window::set_fullscreen_frame(self.win.hwnd, fullscreen, theme::bg());
            if let Ok(p) = &self.player {
                p.resize_now();
            }
        }
        if video.width() > 16.0 && video.height() > 16.0 {
            let ppp = ctx.pixels_per_point();
            self.video_px = ((video.width() * ppp).round() as i32, (video.height() * ppp).round() as i32);
        }
        if !fullscreen {
            self.fit_16_9(ctx, video, maximized);
        }

        for a in view_acts {
            self.view_action(a);
        }
        for a in header_acts {
            self.header_action(ctx, a);
        }
        for a in grid_acts {
            match a {
                GridAction::Play(path) => self.play(path),
                GridAction::ListChanged => self.load_thumbs(None),
                GridAction::SelectGame(key) => {
                    self.prefs.game_filter = key;
                    self.prefs.game_multi.clear();
                    self.lib.visible_count = library::VISIBLE_START;
                    self.load_thumbs(None);
                }
                GridAction::ToggleGameMulti(key) => {
                    // Python `_toggle_game_multi`
                    if key == "All" {
                        self.prefs.game_multi.clear();
                    } else {
                        let gf = self.prefs.game_filter.clone();
                        if self.prefs.game_multi.is_empty() && gf != "All" && !gf.is_empty() && self.lib.cats.norm_map.contains_key(&gf) {
                            self.prefs.game_multi.insert(gf); // keep a single left-click choice
                        }
                        if !self.prefs.game_multi.remove(&key) {
                            self.prefs.game_multi.insert(key);
                        }
                    }
                    self.prefs.game_filter = "All".into();
                    self.prefs.save();
                    self.lib.visible_count = library::VISIBLE_START;
                    self.load_thumbs(None);
                }
                GridAction::RenameCategory(key) => self.rename = RenameDialog::new(&key, &self.lib),
            }
        }
        self.preload_tick(ctx);
        self.dialogs(ctx);
    }

    fn on_exit(&mut self, gl: Option<&glow::Context>) {
        if let Some((_, ctl)) = &self.compress {
            ctl.cancel();
        }
        if let Some(d) = &mut self.share {
            d.close();
        }
        if let Ok(p) = &self.player {
            // Python saves prefs in on_close too
            self.prefs.volume = p.volume.round() as i64;
            self.prefs.save();
            p.shutdown(gl);
        }
        if let Some(sb) = &self.standby {
            sb.shutdown(gl);
        }
    }
}

/// What cloud sync's "Share clip info" writes to clips.json, copied from prefs (UI thread).
fn clip_meta(p: &Prefs, lib: &Library) -> ClipMeta {
    ClipMeta {
        starred: p.starred.clone(),
        liked: p.liked.clone(),
        trims: p.trim_enabled.iter().filter_map(|t| p.trim_raw(t).map(|r| (t.clone(), r))).collect(),
        durations: p
            .raw
            .get("durations")
            .and_then(|d| d.as_object())
            .map(|d| d.iter().filter_map(|(k, v)| Some((k.clone(), scanner::parse_dur(v.as_str()?)?))).collect())
            .unwrap_or_default(),
        groups: p.keyword_groups.clone(),
        labels: lib.cats.norm_map.clone(),
    }
}
