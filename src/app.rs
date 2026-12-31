//! The window: video, on-screen controls, playlist and keyboard shortcuts.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Key, Layout, Modifiers, Rect,
    RichText, Sense, Stroke, Ui, UiBuilder, ViewportCommand, pos2, text::LayoutJob, vec2,
};

use crate::engine::TrackKind;
use crate::fonts::FallbackFonts;
use crate::icons::Icon;
use crate::player::{MAX_VOLUME, MEDIA_EXTENSIONS, Player, format_time};
use crate::video::VideoSurface;

const APP_NAME: &str = "Vid Player";
const ACCENT: Color32 = Color32::from_rgb(255, 122, 69);
const CONTROLS_HEIGHT: f32 = 84.0;
const HIDE_AFTER: Duration = Duration::from_millis(2500);
const DRAG_SEEK_INTERVAL: Duration = Duration::from_millis(80);
const SPEEDS: [f64; 7] = [0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0];

const SHORTCUTS: &[(&str, &str)] = &[
    ("Space / K", "Play or pause"),
    ("Left / Right", "Back or forward 5 seconds"),
    ("J / L", "Back or forward 10 seconds"),
    ("Up / Down", "Volume"),
    ("M", "Mute"),
    ("F / double-click", "Full screen"),
    ("Esc", "Leave full screen"),
    ("[ / ]", "Slower or faster"),
    (", / .", "Previous or next frame"),
    ("P / N", "Previous or next file"),
    ("T", "Show the playlist"),
    ("O", "Open files"),
    ("?", "Show these shortcuts"),
];

pub enum App {
    Ready(Box<PlayerUi>),
    /// The player could not start; the message explains why.
    Broken(String),
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, files: &[String]) -> Self {
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        cc.egui_ctx.all_styles_mut(|style| {
            style.visuals.selection.bg_fill = ACCENT;
            style.visuals.selection.stroke = Stroke::new(1.0, Color32::BLACK);
        });
        match PlayerUi::new(cc, files) {
            Ok(ui) => Self::Ready(Box::new(ui)),
            Err(e) => {
                eprintln!("{e}");
                Self::Broken(e)
            }
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Runs while minimised too, so the playlist goes on.
        if let Self::Ready(app) = self {
            app.player.update();
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        match self {
            Self::Ready(app) => app.ui(ui, frame),
            Self::Broken(message) => show_broken(ui, message),
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Self::Ready(app) = self {
            app.video.destroy();
        }
    }
}

fn show_broken(ui: &mut Ui, message: &str) {
    egui::CentralPanel::default().show(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.3);
            ui.heading("The player could not start");
            ui.add_space(8.0);
            ui.label(message);
        });
    });
}

pub struct PlayerUi {
    player: Player,
    video: VideoSurface,
    /// Files chosen in the open dialog, which runs on its own thread.
    picked: Receiver<Vec<String>>,
    picker: Sender<Vec<String>>,
    last_activity: Instant,
    /// Where the seek bar is being dragged to, and when it last seeked.
    drag: Option<(f64, Instant)>,
    show_playlist: bool,
    show_shortcuts: bool,
    window_title: String,
    fonts: FallbackFonts,
}

impl PlayerUi {
    fn new(cc: &eframe::CreationContext<'_>, files: &[String]) -> Result<Self, String> {
        let ctx = cc.egui_ctx.clone();
        let mut player = Player::new(move || ctx.request_repaint())?;
        let video = VideoSurface::new(cc)?;
        if !files.is_empty() {
            player.open(files, false);
        }
        let (picker, picked) = channel();
        Ok(Self {
            player,
            video,
            picked,
            picker,
            last_activity: Instant::now(),
            drag: None,
            show_playlist: false,
            show_shortcuts: false,
            window_title: String::new(),
            fonts: FallbackFonts::default(),
        })
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.take_files(&ctx);
        self.handle_keys(&ctx);
        self.update_window_title(&ctx);

        if self.show_playlist {
            egui::Panel::right("playlist")
                .default_size(260.0)
                .show(ui, |ui| self.playlist(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::BLACK))
            .show(ui, |ui| self.stage(ui, frame));
        self.shortcuts_window(&ctx);
    }

    /// Picks up files from the open dialog and from drag and drop.
    fn take_files(&mut self, ctx: &egui::Context) {
        while let Ok(files) = self.picked.try_recv() {
            self.player.open(&files, false);
        }
        let dropped: Vec<String> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path())
                .map(|p| p.to_string_lossy().into_owned())
                .collect()
        });
        if !dropped.is_empty() {
            // Dropping onto the open playlist adds to it.
            let append = self.show_playlist && !self.player.idle;
            self.player.open(&dropped, append);
        }
    }

    fn open_dialog(&self, ctx: &egui::Context) {
        // macOS needs the dialog created on the main thread, but waiting for the
        // answer happens elsewhere so that playback goes on.
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Open media")
            .add_filter("Video and audio", MEDIA_EXTENSIONS)
            .add_filter("All files", &["*"])
            .pick_files();
        let (picker, ctx) = (self.picker.clone(), ctx.clone());
        std::thread::spawn(move || {
            if let Some(files) = pollster::block_on(dialog) {
                let paths = files
                    .iter()
                    .map(|f| f.path().to_string_lossy().into_owned())
                    .collect();
                // Fails only when the player is closing.
                let _ = picker.send(paths);
                ctx.request_repaint();
            }
        });
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        // Without this, Space and the arrows would also act on the last button.
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });

        let keys: Vec<(Key, Modifiers, bool)> = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        repeat,
                        modifiers,
                        ..
                    } => Some((*key, *modifiers, *repeat)),
                    _ => None,
                })
                .collect()
        });
        for (key, modifiers, repeat) in keys {
            if modifiers.command || modifiers.alt {
                continue;
            }
            // Holding a key repeats these.
            match key {
                Key::ArrowLeft => self.player.seek_by(-5.0),
                Key::ArrowRight => self.player.seek_by(5.0),
                Key::J => self.player.seek_by(-10.0),
                Key::L => self.player.seek_by(10.0),
                Key::ArrowUp => self.player.set_volume(self.player.volume + 5.0),
                Key::ArrowDown => self.player.set_volume(self.player.volume - 5.0),
                Key::Comma => self.player.step_frame(false, self.video.position()),
                Key::Period => self.player.step_frame(true, self.video.position()),
                _ => {}
            }
            self.last_activity = Instant::now();
            if repeat {
                continue;
            }
            match key {
                Key::Space | Key::K => self.player.toggle_pause(),
                Key::M => self.player.toggle_mute(),
                Key::F => toggle_fullscreen(ctx),
                Key::Escape if self.show_shortcuts => self.show_shortcuts = false,
                Key::Escape => ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false)),
                Key::OpenBracket => self.player.set_speed(self.player.speed - 0.25),
                Key::CloseBracket => self.player.set_speed(self.player.speed + 0.25),
                Key::N => self.player.next(),
                Key::P => self.player.previous(),
                Key::T => self.show_playlist = !self.show_playlist,
                Key::O => self.open_dialog(ctx),
                Key::Questionmark | Key::Slash => self.show_shortcuts = !self.show_shortcuts,
                _ => {}
            }
        }
    }

    fn update_window_title(&mut self, ctx: &egui::Context) {
        let title = if self.player.idle || self.player.title.is_empty() {
            APP_NAME.to_owned()
        } else {
            format!("{} - {APP_NAME}", self.player.title)
        };
        if title != self.window_title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }

    /// The video with everything drawn on top of it.
    fn stage(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let rect = ui.max_rect();
        let response = ui.allocate_rect(rect, Sense::click());

        if self.player.take_opened() {
            self.video.clear();
        }
        if let Some(picture) = self.player.take_frame() {
            self.video.set_frame(picture);
        }
        let scale = ui.ctx().pixels_per_point();
        if let Some((texture, place)) = self.video.show(frame, rect, scale) {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            ui.painter().image(texture, place, uv, Color32::WHITE);
        }
        if self.player.playing {
            // Come back for the next picture, or to move the seek bar.
            let limit = Duration::from_millis(100);
            let next = self.player.next_frame.map_or(limit, |t| t.min(limit));
            ui.ctx().request_repaint_after(next);
        }

        if self.player.idle {
            self.welcome(ui, rect);
        } else {
            // The two clicks of a double-click cancel each other out.
            if response.clicked() {
                self.player.toggle_pause();
            }
            if response.double_clicked() {
                toggle_fullscreen(ui.ctx());
            }
            if !self.player.has_picture() {
                let name = &self.player.title;
                centered_text(ui, rect.center(), name, 22.0, Color32::from_gray(210));
            }
            if response.hovered() {
                let scroll = ui.input(|i| i.smooth_scroll_delta().y);
                if scroll != 0.0 {
                    let volume = self.player.volume + f64::from(scroll) * 0.1;
                    self.player.set_volume(volume);
                    self.last_activity = Instant::now();
                }
            }
        }

        if let Some(error) = &self.player.error {
            let pos = pos2(rect.center().x, rect.top() + 28.0);
            centered_text(ui, pos, error, 15.0, Color32::from_rgb(255, 140, 130));
        }

        let controls_visible = self.controls_visible(ui, rect);
        let covered = if controls_visible {
            CONTROLS_HEIGHT
        } else {
            0.0
        };
        self.subtitles(ui, rect.with_max_y(rect.bottom() - covered));
        if controls_visible {
            let bar =
                Rect::from_min_max(pos2(rect.left(), rect.bottom() - CONTROLS_HEIGHT), rect.max);
            self.controls(ui, bar);
        } else if response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::None);
        }

        if ui.input(|i| !i.raw.hovered_files.is_empty()) {
            ui.painter()
                .rect_filled(rect, 0.0, Color32::from_black_alpha(180));
            centered_text(ui, rect.center(), "Drop to play", 26.0, Color32::WHITE);
        }
    }

    fn subtitles(&mut self, ui: &Ui, area: Rect) {
        let Some(text) = self.player.subtitle() else {
            return;
        };
        self.fonts.cover(ui.ctx(), &text);
        let size = (ui.max_rect().height() * 0.055).clamp(16.0, 64.0);
        let font = FontId::proportional(size);
        let layout = |color| {
            let mut job = LayoutJob::simple(text.clone(), font.clone(), color, area.width() * 0.9);
            job.halign = Align::Center;
            ui.painter().layout_job(job)
        };
        let words = layout(Color32::WHITE);
        let outline = layout(Color32::BLACK);
        let place = pos2(area.center().x, area.bottom() - words.size().y - size * 0.5);
        let width = (size * 0.06).max(1.0);
        for step in 0..12 {
            let angle = step as f32 / 12.0 * std::f32::consts::TAU;
            let shifted = place + width * egui::Vec2::angled(angle);
            ui.painter()
                .galley(shifted, outline.clone(), Color32::BLACK);
        }
        ui.painter().galley(place, words, Color32::WHITE);
    }

    /// Controls hide during video playback once the mouse rests.
    fn controls_visible(&mut self, ui: &Ui, rect: Rect) -> bool {
        let bar_top = rect.bottom() - CONTROLS_HEIGHT;
        let (moved, over_bar) = ui.input(|i| {
            let moved = i.pointer.delta() != egui::Vec2::ZERO || i.pointer.any_down();
            let over_bar = i
                .pointer
                .hover_pos()
                .is_some_and(|p| rect.contains(p) && p.y > bar_top);
            (moved, over_bar)
        });
        if moved {
            self.last_activity = Instant::now();
        }
        if self.player.paused
            || self.player.ended
            || !self.player.has_video
            || self.drag.is_some()
            || over_bar
            || egui::Popup::is_any_open(ui.ctx())
        {
            return true;
        }
        match HIDE_AFTER.checked_sub(self.last_activity.elapsed()) {
            Some(left) => {
                ui.ctx().request_repaint_after(left);
                true
            }
            None => false,
        }
    }

    fn welcome(&mut self, ui: &mut Ui, rect: Rect) {
        let center = rect.center();
        centered_text(ui, center - vec2(0.0, 70.0), APP_NAME, 34.0, Color32::WHITE);
        centered_text(
            ui,
            center - vec2(0.0, 32.0),
            "Drop a video or song here",
            16.0,
            Color32::from_gray(160),
        );
        let button =
            egui::Button::new(RichText::new("Open files").size(16.0).color(Color32::BLACK))
                .fill(ACCENT)
                .corner_radius(8.0);
        if ui
            .put(
                Rect::from_center_size(center + vec2(0.0, 16.0), vec2(140.0, 40.0)),
                button,
            )
            .clicked()
        {
            self.open_dialog(ui.ctx());
        }
    }

    fn controls(&mut self, ui: &mut Ui, bar: Rect) {
        ui.painter()
            .rect_filled(bar, 0.0, Color32::from_black_alpha(190));
        // Stops clicks between the buttons from pausing the video.
        ui.interact(bar, ui.scope_id().with("controls"), Sense::click());

        let inner = bar.shrink2(vec2(16.0, 0.0));
        let seek = Rect::from_min_size(inner.min + vec2(0.0, 6.0), vec2(inner.width(), 24.0));
        self.seek_bar(ui, seek);

        let row = Rect::from_min_max(
            pos2(inner.left(), seek.bottom() + 4.0),
            inner.max - vec2(0.0, 10.0),
        );
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(row)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                self.transport(ui);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.options(ui));
            },
        );
    }

    fn seek_bar(&mut self, ui: &mut Ui, rect: Rect) {
        let duration = self.player.duration;
        let seekable = !self.player.idle && duration > 0.0;
        let sense = if seekable {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        };
        let response = ui.interact(rect, ui.scope_id().with("seek"), sense);
        let time_at =
            |x: f32| f64::from(((x - rect.left()) / rect.width()).clamp(0.0, 1.0)) * duration;

        if seekable && let Some(pointer) = response.interact_pointer_pos() {
            let target = time_at(pointer.x);
            if response.drag_stopped() || response.clicked() {
                self.player.seek_to(target, true);
                self.player.position = target;
                self.drag = None;
            } else if response.is_pointer_button_down_on() {
                // Preview nearby keyframes while dragging, then land exactly.
                let last = self.drag.map(|(_, at)| at);
                let due = last.is_none_or(|at| at.elapsed() >= DRAG_SEEK_INTERVAL);
                if due {
                    self.player.seek_to(target, false);
                }
                let at = if due {
                    Instant::now()
                } else {
                    last.unwrap_or_else(Instant::now)
                };
                self.drag = Some((target, at));
            }
        } else {
            self.drag = None;
        }

        let position = self.drag.map_or(self.player.position, |(target, _)| target);
        let fraction = if seekable {
            (position / duration).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let active = seekable && (response.hovered() || self.drag.is_some());
        let height = if active { 6.0 } else { 4.0 };
        let track = Rect::from_center_size(rect.center(), vec2(rect.width(), height));
        let knob = pos2(track.left() + track.width() * fraction, track.center().y);
        let radius = CornerRadius::same(3);
        ui.painter()
            .rect_filled(track, radius, Color32::from_white_alpha(60));
        ui.painter().rect_filled(
            Rect::from_min_max(track.min, pos2(knob.x, track.max.y)),
            radius,
            ACCENT,
        );
        if active {
            ui.painter().circle_filled(knob, 7.0, ACCENT);
            if let Some(pointer) = ui.input(|i| i.pointer.hover_pos()) {
                let x = pointer.x.clamp(rect.left() + 24.0, rect.right() - 24.0);
                let text = format_time(time_at(pointer.x));
                centered_text(ui, pos2(x, rect.top() - 14.0), &text, 14.0, Color32::WHITE);
            }
        }
    }

    fn transport(&mut self, ui: &mut Ui) {
        if icon_button(ui, Icon::Previous, "Previous (P)").clicked() {
            self.player.previous();
        }
        let playing = !self.player.idle && !self.player.paused && !self.player.ended;
        let (icon, hint) = if playing {
            (Icon::Pause, "Pause (Space)")
        } else {
            (Icon::Play, "Play (Space)")
        };
        if icon_button(ui, icon, hint).clicked() {
            if self.player.idle {
                self.open_dialog(ui.ctx());
            } else {
                self.player.toggle_pause();
            }
        }
        if icon_button(ui, Icon::Next, "Next (N)").clicked() {
            self.player.next();
        }

        let icon = if self.player.muted || self.player.volume <= 0.0 {
            Icon::Muted
        } else {
            Icon::Volume
        };
        if icon_button(ui, icon, "Mute (M)").clicked() {
            self.player.toggle_mute();
        }
        let mut volume = self.player.volume;
        ui.spacing_mut().slider_width = 90.0;
        let hint = format!("Volume {volume:.0}%");
        let slider = egui::Slider::new(&mut volume, 0.0..=MAX_VOLUME)
            .show_value(false)
            .trailing_fill(true);
        if ui.add(slider).on_hover_text(hint).changed() {
            self.player.set_volume(volume);
        }

        let position = self.drag.map_or(self.player.position, |(target, _)| target);
        ui.add_space(6.0);
        ui.label(
            RichText::new(format!(
                "{} / {}",
                format_time(position),
                format_time(self.player.duration)
            ))
            .color(Color32::from_gray(220)),
        );
    }

    /// Right-hand buttons, added from right to left.
    fn options(&mut self, ui: &mut Ui) {
        if icon_button(ui, Icon::Fullscreen, "Full screen (F)").clicked() {
            toggle_fullscreen(ui.ctx());
        }
        if icon_button(ui, Icon::Playlist, "Playlist (T)").clicked() {
            self.show_playlist = !self.show_playlist;
        }
        if icon_button(ui, Icon::Folder, "Open files (O)").clicked() {
            self.open_dialog(ui.ctx());
        }
        ui.menu_button(format!("{}x", self.player.speed), |ui| {
            for speed in SPEEDS {
                let selected = (self.player.speed - speed).abs() < 0.01;
                if ui.selectable_label(selected, format!("{speed}x")).clicked() {
                    self.player.set_speed(speed);
                    ui.close();
                }
            }
        });
        self.track_menu(ui, "Subtitles", TrackKind::Subtitle);
        self.track_menu(ui, "Audio", TrackKind::Audio);
    }

    fn track_menu(&mut self, ui: &mut Ui, title: &str, kind: TrackKind) {
        let tracks: Vec<_> = self
            .player
            .tracks
            .iter()
            .filter(|t| t.kind == kind)
            .cloned()
            .collect();
        ui.add_enabled_ui(!tracks.is_empty(), |ui| {
            ui.menu_button(title, |ui| {
                let none = !tracks.iter().any(|t| t.selected);
                if ui.selectable_label(none, "Off").clicked() {
                    self.player.select_track(kind, None);
                    ui.close();
                }
                for track in &tracks {
                    if ui.selectable_label(track.selected, &track.label).clicked() {
                        self.player.select_track(kind, Some(track.id));
                        ui.close();
                    }
                }
            });
        });
    }

    fn playlist(&mut self, ui: &mut Ui) {
        ui.add_space(8.0);
        ui.heading("Playlist");
        ui.add_space(4.0);
        if self.player.playlist.is_empty() {
            ui.weak("Drop files here, or press O to open some.");
        }
        let mut play = None;
        let mut remove = None;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                for (index, item) in self.player.playlist.iter().enumerate() {
                    let row = vec2(ui.available_width(), 26.0);
                    ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
                        if sized_icon_button(ui, Icon::Close, "Remove from playlist", 22.0, 0.6)
                            .clicked()
                        {
                            remove = Some(index);
                        }
                        let size = vec2(ui.available_width(), 24.0);
                        let row = egui::Button::selectable(item.current, &item.name)
                            .truncate()
                            .min_size(size);
                        if ui.add(row).on_hover_text(&item.name).clicked() {
                            play = Some(index);
                        }
                    });
                }
            });
        if let Some(index) = play {
            self.player.play_index(index);
        }
        if let Some(index) = remove {
            self.player.remove_index(index);
        }
    }

    fn shortcuts_window(&mut self, ctx: &egui::Context) {
        egui::Window::new("Keyboard shortcuts")
            .open(&mut self.show_shortcuts)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, -20.0))
            .show(ctx, |ui| {
                egui::Grid::new("shortcuts")
                    .num_columns(2)
                    .spacing(vec2(24.0, 6.0))
                    .show(ui, |ui| {
                        for (keys, action) in SHORTCUTS {
                            ui.strong(*keys);
                            ui.label(*action);
                            ui.end_row();
                        }
                    });
            });
    }
}

fn toggle_fullscreen(ctx: &egui::Context) {
    let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
    ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!fullscreen));
}

fn icon_button(ui: &mut Ui, icon: Icon, hint: &str) -> egui::Response {
    sized_icon_button(ui, icon, hint, 34.0, 1.0)
}

fn sized_icon_button(ui: &mut Ui, icon: Icon, hint: &str, side: f32, scale: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(side, side), Sense::click());
    // Names the button for screen readers.
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, hint));
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, 6.0, Color32::from_white_alpha(30));
    }
    icon.paint(ui.painter(), rect, scale, Color32::WHITE);
    response.on_hover_text(hint)
}

fn centered_text(ui: &Ui, pos: egui::Pos2, text: &str, size: f32, color: Color32) {
    ui.painter().text(
        pos,
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(size),
        color,
    );
}
