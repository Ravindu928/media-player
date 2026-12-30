//! Playback state and actions, independent of how the interface looks.

use std::path::Path;
use std::rc::Rc;

use serde_json::Value as Json;

use crate::mpv::{Event, Kind, Mpv, Value};

pub const MAX_VOLUME: f64 = 130.0;
const SUBTITLE_EXTENSIONS: &[&str] = &["srt", "ass", "ssa", "vtt", "sub", "sup", "idx"];
pub const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "webm", "avi", "mov", "m4v", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts", "3gp",
    "ogv", "mp3", "flac", "wav", "ogg", "opus", "m4a", "aac", "wma", "aiff", "m3u", "m3u8",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub id: i64,
    pub kind: String,
    pub label: String,
    pub selected: bool,
    pub album_art: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistItem {
    pub name: String,
    pub current: bool,
}

pub struct Player {
    pub mpv: Rc<Mpv>,
    pub position: f64,
    pub duration: f64,
    pub paused: bool,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    /// Nothing is open.
    pub idle: bool,
    pub ended: bool,
    pub title: String,
    pub tracks: Vec<Track>,
    pub playlist: Vec<PlaylistItem>,
    pub error: Option<String>,
    subtitle_position: i32,
}

impl Player {
    pub fn new(
        extra_options: &[(String, String)],
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let mut options: Vec<(String, String)> = [
            ("vo", "libmpv"),
            ("hwdec", "auto-safe"),
            ("idle", "yes"),
            // Stay on the last frame at the end instead of closing the file.
            ("keep-open", "yes"),
            ("sub-auto", "fuzzy"),
            ("osd-level", "0"),
            ("ytdl", "no"),
            ("volume-max", "130"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .to_vec();
        options.extend_from_slice(extra_options);

        let mpv = Mpv::new(&options, notify)?;
        for (name, kind) in [
            ("time-pos", Kind::Double),
            ("duration", Kind::Double),
            ("pause", Kind::Flag),
            ("volume", Kind::Double),
            ("mute", Kind::Flag),
            ("speed", Kind::Double),
            ("idle-active", Kind::Flag),
            ("eof-reached", Kind::Flag),
            ("media-title", Kind::Text),
            ("track-list", Kind::Text),
            ("playlist", Kind::Text),
        ] {
            mpv.observe(name, kind);
        }
        Ok(Self {
            mpv: Rc::new(mpv),
            position: 0.0,
            duration: 0.0,
            paused: false,
            volume: 100.0,
            muted: false,
            speed: 1.0,
            idle: true,
            ended: false,
            title: String::new(),
            tracks: Vec::new(),
            playlist: Vec::new(),
            error: None,
            subtitle_position: 100,
        })
    }

    /// Applies everything mpv reported since the last call.
    pub fn update(&mut self) {
        while let Some(event) = self.mpv.poll_event() {
            match event {
                Event::Property(name, value) => self.apply(&name, value),
                Event::FileLoaded => self.error = None,
                Event::FileFailed(e) => self.error = Some(format!("Could not play this file: {e}")),
                Event::CommandFailed(e) => eprintln!("mpv command failed: {e}"),
                Event::Shutdown => break,
            }
        }
    }

    fn apply(&mut self, name: &str, value: Value) {
        let number = match value {
            Value::Double(v) => v,
            _ => 0.0,
        };
        let flag = value == Value::Flag(true);
        let text = match value {
            Value::Text(t) => t,
            _ => String::new(),
        };
        match name {
            "time-pos" => self.position = number,
            "duration" => self.duration = number,
            "pause" => self.paused = flag,
            "volume" => self.volume = number,
            "mute" => self.muted = flag,
            "speed" => self.speed = number,
            "idle-active" => self.idle = flag,
            "eof-reached" => self.ended = flag,
            "media-title" => self.title = text,
            "track-list" => self.tracks = parse_tracks(&text),
            "playlist" => self.playlist = parse_playlist(&text),
            _ => {}
        }
    }

    /// Opens files, folders or URLs. The first one starts right away unless
    /// `append` is set. Subtitle files are added to what is playing.
    pub fn open(&mut self, paths: &[String], append: bool) {
        let mut append = append;
        for path in paths {
            if is_subtitle(path) && !self.idle {
                self.mpv.command(&["sub-add", path, "select"]);
                continue;
            }
            let mode = if append { "append-play" } else { "replace" };
            self.mpv.command(&["loadfile", path, mode]);
            append = true;
        }
        self.error = None;
        self.mpv.set("pause", "no");
    }

    pub fn toggle_pause(&self) {
        if self.idle {
            return;
        }
        if self.ended {
            self.mpv.command(&["seek", "0", "absolute"]);
            self.mpv.set("pause", "no");
        } else {
            self.mpv.command(&["cycle", "pause"]);
        }
    }

    pub fn seek_by(&self, seconds: f64) {
        if !self.idle {
            self.mpv
                .command(&["seek", &seconds.to_string(), "relative"]);
        }
    }

    /// `exact` is slower than jumping to a nearby keyframe.
    pub fn seek_to(&self, seconds: f64, exact: bool) {
        let mode = if exact {
            "absolute+exact"
        } else {
            "absolute+keyframes"
        };
        self.mpv.command(&["seek", &seconds.to_string(), mode]);
    }

    pub fn set_volume(&mut self, volume: f64) {
        self.volume = volume.clamp(0.0, MAX_VOLUME);
        self.mpv.set("volume", &self.volume.to_string());
        if self.muted {
            self.toggle_mute();
        }
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        self.mpv.set("mute", if self.muted { "yes" } else { "no" });
    }

    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed.clamp(0.25, 4.0);
        self.mpv.set("speed", &self.speed.to_string());
    }

    pub fn step_frame(&self, forward: bool) {
        if !self.idle {
            let command = if forward {
                "frame-step"
            } else {
                "frame-back-step"
            };
            self.mpv.command(&[command]);
        }
    }

    pub fn next(&self) {
        if self
            .current_index()
            .is_some_and(|i| i + 1 < self.playlist.len())
        {
            self.mpv.command(&["playlist-next"]);
            self.mpv.set("pause", "no");
        }
    }

    /// Goes back to the start, or to the previous item when near the start.
    pub fn previous(&self) {
        if self.position > 3.0 || self.current_index().unwrap_or(0) == 0 {
            if !self.idle {
                self.seek_to(0.0, true);
            }
        } else {
            self.mpv.command(&["playlist-prev"]);
            self.mpv.set("pause", "no");
        }
    }

    pub fn play_index(&self, index: usize) {
        self.mpv
            .command(&["playlist-play-index", &index.to_string()]);
        self.mpv.set("pause", "no");
    }

    pub fn remove_index(&self, index: usize) {
        self.mpv.command(&["playlist-remove", &index.to_string()]);
    }

    pub fn select_track(&self, kind: &str, id: Option<i64>) {
        let property = match kind {
            "audio" => "aid",
            "sub" => "sid",
            _ => return,
        };
        let id = id.map_or("no".to_owned(), |id| id.to_string());
        self.mpv.set(property, &id);
    }

    /// Height of the subtitles in percent, where 100 is the bottom.
    pub fn set_subtitle_position(&mut self, percent: i32) {
        if percent != self.subtitle_position {
            self.subtitle_position = percent;
            self.mpv.set("sub-pos", &percent.to_string());
        }
    }

    pub fn current_index(&self) -> Option<usize> {
        self.playlist.iter().position(|item| item.current)
    }

    /// Whether there are moving pictures, as opposed to audio with a cover.
    pub fn has_video(&self) -> bool {
        self.tracks
            .iter()
            .any(|t| t.kind == "video" && t.selected && !t.album_art)
    }

    pub fn has_picture(&self) -> bool {
        self.tracks.iter().any(|t| t.kind == "video" && t.selected)
    }
}

fn parse_tracks(json: &str) -> Vec<Track> {
    let list: Vec<Json> = serde_json::from_str(json).unwrap_or_default();
    list.iter()
        .filter_map(|t| {
            let id = t["id"].as_i64()?;
            let details: Vec<&str> = ["title", "lang", "codec"]
                .iter()
                .filter_map(|key| t[*key].as_str())
                .collect();
            Some(Track {
                id,
                kind: t["type"].as_str()?.to_owned(),
                label: format!("{id}: {}", details.join(", ")),
                selected: t["selected"].as_bool().unwrap_or(false),
                album_art: t["albumart"].as_bool().unwrap_or(false),
            })
        })
        .collect()
}

fn parse_playlist(json: &str) -> Vec<PlaylistItem> {
    let list: Vec<Json> = serde_json::from_str(json).unwrap_or_default();
    list.iter()
        .map(|item| {
            let file = item["filename"].as_str().unwrap_or_default();
            let name = item["title"]
                .as_str()
                .map_or_else(|| display_name(file), str::to_owned);
            PlaylistItem {
                name,
                current: item["current"].as_bool().unwrap_or(false),
            }
        })
        .collect()
}

fn display_name(path: &str) -> String {
    if path.contains("://") {
        return path.to_owned();
    }
    Path::new(path)
        .file_name()
        .map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned())
}

pub fn is_subtitle(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SUBTITLE_EXTENSIONS.contains(&e.to_lowercase().as_str()))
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
    fn recognises_subtitles() {
        assert!(is_subtitle("/a/b.SRT"));
        assert!(!is_subtitle("/a/b.mkv"));
        assert!(!is_subtitle("srt"));
    }

    #[test]
    fn parses_tracks() {
        let tracks = parse_tracks(
            r#"[{"id":1,"type":"video","codec":"h264","selected":true,"albumart":false},
                {"id":2,"type":"audio","lang":"en","title":"Main","codec":"aac"}]"#,
        );
        assert_eq!(tracks.len(), 2);
        assert!(tracks[0].selected && !tracks[1].selected);
        assert_eq!(tracks[1].label, "2: Main, en, aac");
        assert!(parse_tracks("").is_empty());
    }

    #[test]
    fn parses_playlist() {
        let items = parse_playlist(
            r#"[{"filename":"/v/one.mp4","current":true},{"filename":"https://x.test/a"}]"#,
        );
        assert_eq!(items[0].name, "one.mp4");
        assert!(items[0].current);
        assert_eq!(items[1].name, "https://x.test/a");
    }
}
