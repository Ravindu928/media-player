//! The playlist and the actions of the interface, on top of the engine.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::engine::subtitles::{self, is_subtitle};
use crate::engine::{Engine, TrackKind, VideoFrame};

pub const MAX_VOLUME: f64 = 130.0;
pub const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "webm", "avi", "mov", "m4v", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts", "3gp",
    "ogv", "mp3", "flac", "wav", "ogg", "opus", "m4a", "aac", "wma", "aiff", "m3u", "m3u8",
];

#[derive(Debug, Clone, PartialEq)]
pub struct TrackEntry {
    pub id: usize,
    pub kind: TrackKind,
    pub label: String,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistItem {
    pub path: String,
    pub name: String,
    pub current: bool,
}

pub struct Player {
    engine: Engine,
    pub position: f64,
    pub duration: f64,
    pub paused: bool,
    pub playing: bool,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    /// Nothing is open.
    pub idle: bool,
    pub ended: bool,
    pub title: String,
    pub tracks: Vec<TrackEntry>,
    pub playlist: Vec<PlaylistItem>,
    pub error: Option<String>,
    pub next_frame: Option<Duration>,
    pub has_video: bool,
    has_cover: bool,
    /// The file finished opening, so its subtitles were looked for.
    ready: bool,
    /// A new file was started since [`Self::take_opened`] was last called.
    opened: bool,
    subtitle_track: Option<usize>,
    subtitle_files: Vec<(usize, String)>,
}

impl Player {
    pub fn new(notify: impl Fn() + Send + Sync + 'static) -> Result<Self, String> {
        Ok(Self {
            engine: Engine::new(notify)?,
            position: 0.0,
            duration: 0.0,
            paused: false,
            playing: false,
            volume: 100.0,
            muted: false,
            speed: 1.0,
            idle: true,
            ended: false,
            title: String::new(),
            tracks: Vec::new(),
            playlist: Vec::new(),
            error: None,
            next_frame: None,
            has_video: false,
            has_cover: false,
            ready: false,
            opened: false,
            subtitle_track: None,
            subtitle_files: Vec::new(),
        })
    }

    /// Takes over what happened in the engine since the last call.
    pub fn update(&mut self) {
        if self.idle {
            return;
        }
        let status = self.engine.status();
        if let Some(error) = status.error {
            let name = self.current_name();
            self.error = Some(format!("Could not play {name}: {error}"));
            if !status.opened {
                if !self.advance() {
                    self.close();
                }
                return;
            }
        }
        if status.opened && !self.ready {
            self.ready = true;
            self.find_subtitles(&status.tracks);
        }
        self.position = status.position;
        self.duration = status.duration;
        self.playing = status.playing;
        self.has_video = status.has_video;
        self.has_cover = status.has_cover || self.has_cover;
        self.next_frame = status.next_frame;
        self.title = status.title.unwrap_or_else(|| self.current_name());

        self.tracks = status
            .tracks
            .into_iter()
            .map(|t| TrackEntry {
                selected: Some(t.id) == status.audio_track || Some(t.id) == self.subtitle_track,
                id: t.id,
                kind: t.kind,
                label: t.label,
            })
            .collect();
        self.tracks
            .extend(self.subtitle_files.iter().map(|(id, name)| TrackEntry {
                id: *id,
                kind: TrackKind::Subtitle,
                label: name.clone(),
                selected: Some(*id) == self.subtitle_track,
            }));

        self.ended = status.ended && !self.advance();
    }

    fn find_subtitles(&mut self, tracks: &[crate::engine::Track]) {
        let inside = tracks.iter().find(|t| t.kind == TrackKind::Subtitle);
        self.subtitle_track = inside.map(|t| t.id);
        let Some(path) = self.current_index().map(|i| self.playlist[i].path.clone()) else {
            return;
        };
        if is_url(&path) {
            return;
        }
        // Added last to first, so that the first one ends up selected.
        for file in subtitles::files_beside(Path::new(&path)).iter().rev() {
            if let Err(e) = self.add_subtitles(file) {
                eprintln!("{}: {e}", file.display());
            }
        }
    }

    fn add_subtitles(&mut self, path: &Path) -> Result<(), String> {
        let id = self.engine.add_subtitles(path)?;
        let name = path.to_string_lossy();
        self.subtitle_files.push((id, display_name(&name)));
        self.subtitle_track = Some(id);
        Ok(())
    }

    /// Opens files, folders or URLs. The first one starts right away unless
    /// `append` is set. Subtitle files are added to what is playing.
    pub fn open(&mut self, paths: &[String], append: bool) {
        self.error = None;
        let mut media = Vec::new();
        for path in paths {
            if is_subtitle(Path::new(path)) {
                let result = if self.idle {
                    Err("open a video first".to_owned())
                } else {
                    self.add_subtitles(Path::new(path))
                };
                if let Err(e) = result {
                    self.error = Some(format!("Could not add {}: {e}", display_name(path)));
                }
            } else {
                media.extend(expand(path));
            }
        }
        if media.is_empty() {
            if self.error.is_none()
                && !paths.is_empty()
                && !paths.iter().all(|p| is_subtitle(Path::new(p)))
            {
                self.error = Some("There is nothing to play there".to_owned());
            }
            return;
        }
        let start = if append { self.playlist.len() } else { 0 };
        if !append {
            self.playlist.clear();
        }
        self.playlist
            .extend(media.into_iter().map(|path| PlaylistItem {
                name: display_name(&path),
                path,
                current: false,
            }));
        if self.idle || !append {
            self.play_index(start);
        }
    }

    pub fn play_index(&mut self, index: usize) {
        if index >= self.playlist.len() {
            return;
        }
        self.error = None;
        self.start(index);
    }

    /// Keeps the error on screen, unlike [`Self::play_index`].
    fn start(&mut self, index: usize) {
        for (i, item) in self.playlist.iter_mut().enumerate() {
            item.current = i == index;
        }
        self.reset();
        self.idle = false;
        self.opened = true;
        self.title = self.current_name();
        self.set_paused(false);
        self.engine.open(&self.playlist[index].path);
    }

    fn reset(&mut self) {
        self.position = 0.0;
        self.duration = 0.0;
        self.playing = false;
        self.ended = false;
        self.ready = false;
        self.has_video = false;
        self.has_cover = false;
        self.next_frame = None;
        self.tracks.clear();
        self.subtitle_files.clear();
        self.subtitle_track = None;
    }

    fn close(&mut self) {
        self.engine.close();
        self.reset();
        self.idle = true;
        self.opened = true;
        for item in &mut self.playlist {
            item.current = false;
        }
    }

    /// Goes on to the next file, if there is one.
    fn advance(&mut self) -> bool {
        match self.current_index() {
            Some(i) if i + 1 < self.playlist.len() => {
                self.start(i + 1);
                true
            }
            _ => false,
        }
    }

    pub fn take_frame(&mut self) -> Option<VideoFrame> {
        self.engine.take_frame()
    }

    /// Whether the picture on screen belongs to an earlier file.
    pub fn take_opened(&mut self) -> bool {
        std::mem::take(&mut self.opened)
    }

    pub fn subtitle(&self) -> Option<String> {
        self.engine.subtitle(self.subtitle_track?)
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.engine.set_paused(paused);
    }

    pub fn toggle_pause(&mut self) {
        if self.idle {
            return;
        }
        if self.ended {
            self.seek_to(0.0, true);
            self.set_paused(false);
        } else {
            self.set_paused(!self.paused);
        }
    }

    pub fn seek_by(&mut self, seconds: f64) {
        if !self.idle {
            self.seek_to(self.position + seconds, true);
        }
    }

    /// `exact` is slower than jumping to a nearby keyframe.
    pub fn seek_to(&mut self, seconds: f64, exact: bool) {
        self.engine.seek(seconds, exact);
        // Pressing a key twice within one update moves twice as far.
        self.position = seconds.clamp(0.0, self.duration.max(0.0));
        self.ended = false;
    }

    pub fn set_volume(&mut self, volume: f64) {
        self.volume = volume.clamp(0.0, MAX_VOLUME);
        self.muted = false;
        self.apply_volume();
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        self.apply_volume();
    }

    fn apply_volume(&mut self) {
        // Loudness is felt in ratios, so a straight line would do most of its
        // work in the lowest part of the slider.
        let gain = if self.muted {
            0.0
        } else {
            (self.volume / 100.0).powi(3)
        };
        self.engine.set_gain(gain as f32);
    }

    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed.clamp(0.25, 4.0);
        self.engine.set_speed(self.speed);
    }

    /// Moves by one picture. `shown` is the start and length of the current one.
    pub fn step_frame(&mut self, forward: bool, shown: Option<(f64, f64)>) {
        let (false, Some((start, length))) = (self.idle || !self.has_video, shown) else {
            return;
        };
        self.set_paused(true);
        if forward {
            self.engine.step_forward();
        } else {
            self.engine.seek((start - length * 0.5).max(0.0), true);
        }
    }

    pub fn next(&mut self) {
        if let Some(i) = self.current_index() {
            self.play_index(i + 1);
        }
    }

    /// Goes back to the start, or to the previous item when near the start.
    pub fn previous(&mut self) {
        match self.current_index() {
            Some(i) if i > 0 && self.position <= 3.0 => self.play_index(i - 1),
            Some(_) => self.seek_to(0.0, true),
            None => {}
        }
    }

    pub fn remove_index(&mut self, index: usize) {
        if index >= self.playlist.len() {
            return;
        }
        let was_current = self.playlist.remove(index).current;
        if was_current {
            if index < self.playlist.len() {
                self.play_index(index);
            } else {
                self.close();
            }
        }
    }

    pub fn select_track(&mut self, kind: TrackKind, id: Option<usize>) {
        match kind {
            TrackKind::Audio => self.engine.select_audio(id),
            TrackKind::Subtitle => self.subtitle_track = id,
        }
    }

    pub fn current_index(&self) -> Option<usize> {
        self.playlist.iter().position(|item| item.current)
    }

    fn current_name(&self) -> String {
        self.current_index()
            .map(|i| self.playlist[i].name.clone())
            .unwrap_or_default()
    }

    pub fn has_picture(&self) -> bool {
        self.has_video || self.has_cover
    }
}

fn is_url(path: &str) -> bool {
    path.contains("://")
}

/// Lists the media files behind a path: a folder's, a playlist's, or itself.
fn expand(path: &str) -> Vec<String> {
    if is_url(path) {
        return vec![path.to_owned()];
    }
    let file = Path::new(path);
    if file.is_dir() {
        let Ok(entries) = std::fs::read_dir(file) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|p| p.is_file() && has_extension(p, MEDIA_EXTENSIONS))
            .collect();
        files.sort();
        return files
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
    }
    if has_extension(file, &["m3u", "m3u8"])
        && let Ok(text) = std::fs::read(file)
    {
        let text = String::from_utf8_lossy(&text);
        // The same format also describes streams in pieces, which FFmpeg reads.
        if !text.contains("#EXT-X-") {
            return parse_m3u(&text, file.parent().unwrap_or(Path::new("")));
        }
    }
    vec![path.to_owned()]
}

fn parse_m3u(text: &str, folder: &Path) -> Vec<String> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            if is_url(line) {
                line.to_owned()
            } else {
                folder.join(line).to_string_lossy().into_owned()
            }
        })
        .collect()
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| extensions.contains(&e.to_lowercase().as_str()))
}

fn display_name(path: &str) -> String {
    if is_url(path) {
        return path.to_owned();
    }
    Path::new(path)
        .file_name()
        .map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned())
}

pub fn format_time(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_times() {
        assert_eq!(format_time(0.0), "0:00");
        assert_eq!(format_time(-1.0), "0:00");
        assert_eq!(format_time(65.9), "1:05");
        assert_eq!(format_time(3661.0), "1:01:01");
    }

    #[test]
    fn reads_playlists() {
        let text = "#EXTM3U\n#EXTINF:3,One\none.mp3\r\n\nhttps://x.test/a\n/abs/two.mp3\n";
        assert_eq!(
            parse_m3u(text, Path::new("/music")),
            ["/music/one.mp3", "https://x.test/a", "/abs/two.mp3"]
        );
    }

    #[test]
    fn names_items() {
        assert_eq!(display_name("/v/one.mp4"), "one.mp4");
        assert_eq!(display_name("https://x.test/a"), "https://x.test/a");
    }
}
