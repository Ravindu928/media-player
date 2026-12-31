//! The playback engine.
//!
//! FFmpeg's libraries read the container and decode the formats. Everything
//! else happens here: threading and buffering, keeping picture and sound
//! together, seeking, speed changes, volume and subtitles.

mod audio;
mod clock;
mod demux;
mod state;
mod stretch;
pub mod subtitles;
mod video;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

pub use state::{Track, TrackKind};
pub use video::{Matrix, VideoFrame};

use audio::Output;
use state::{Seek, Shared, State};
use subtitles::Cue;

/// Ids of subtitle files, kept clear of the streams inside the media file.
const FIRST_EXTERNAL_TRACK: usize = 10_000;

/// One open file and its threads.
struct Session {
    shared: Arc<Shared>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // The threads notice and finish by themselves; waiting for them could
        // hold up the window while a network read times out.
        self.cancelled.store(true, Ordering::Relaxed);
        self.shared.lock().stop = true;
        self.shared.wake_threads();
    }
}

/// What the window needs to know, read in one go.
#[derive(Debug, Clone, Default)]
pub struct Status {
    pub opened: bool,
    pub error: Option<String>,
    pub title: Option<String>,
    pub position: f64,
    pub duration: f64,
    pub playing: bool,
    pub ended: bool,
    pub has_video: bool,
    pub has_cover: bool,
    pub tracks: Vec<Track>,
    pub audio_track: Option<usize>,
    /// Real time until the next picture is due.
    pub next_frame: Option<Duration>,
}

pub struct Engine {
    notify: Arc<dyn Fn() + Send + Sync>,
    output: Option<Output>,
    session: Option<Session>,
    speed: f64,
    paused: bool,
    gain: f32,
    external_tracks: usize,
}

impl Engine {
    /// `notify` is called from other threads when the window should redraw.
    pub fn new(notify: impl Fn() + Send + Sync + 'static) -> Result<Self, String> {
        ffmpeg_next::init().map_err(|e| e.to_string())?;
        ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Fatal);
        Ok(Self {
            notify: Arc::new(notify),
            output: None,
            session: None,
            speed: 1.0,
            paused: false,
            gain: 1.0,
            external_tracks: 0,
        })
    }

    /// Opens a file or URL in the background and plays it.
    pub fn open(&mut self, path: &str) {
        self.session = None;
        if self.output.as_ref().is_none_or(Output::failed) {
            self.output = Output::open()
                .inspect_err(|e| eprintln!("Playing without sound: {e}"))
                .ok();
        }
        let notify = self.notify.clone();
        let state = State::new(self.speed, self.paused);
        let shared = Shared::new(state, Box::new(move || notify()));
        let cancelled = Arc::new(AtomicBool::new(false));
        let rate = self.output.as_ref().map(|o| o.rate);
        if let Some(output) = &self.output {
            output.set_gain(self.gain);
            output.set_source(Some(shared.clone()));
        }
        self.session = Some(Session {
            shared: shared.clone(),
            cancelled: cancelled.clone(),
        });
        let path = path.to_owned();
        thread::spawn(move || demux::run(&shared, &path, rate, cancelled));
    }

    /// Closes the file and lets go of the sound card.
    pub fn close(&mut self) {
        self.session = None;
        self.output = None;
    }

    pub fn status(&mut self) -> Status {
        self.replace_failed_output();
        let Some(session) = &self.session else {
            return Status::default();
        };
        let state = session.shared.lock();
        let now = Instant::now();
        let next = state.frames.front().map(|f| f.position);
        let position = state.clock.at(now).max(0.0);
        Status {
            opened: state.opened,
            error: state.error.clone(),
            title: state.title.clone(),
            position: if state.duration > 0.0 {
                position.min(state.duration)
            } else {
                position
            },
            duration: state.duration,
            playing: state.playing(),
            ended: state.ended,
            has_video: state.video_packets.active,
            has_cover: state.cover.is_some(),
            tracks: state.tracks.clone(),
            audio_track: state.audio_track,
            next_frame: next.and_then(|p| state.clock.time_until(p, now)),
        }
    }

    /// The next picture, once it is time to show it.
    pub fn take_frame(&mut self) -> Option<VideoFrame> {
        let shared = &self.session.as_ref()?.shared;
        let mut state = shared.lock();
        let frame = state
            .cover
            .take()
            .or_else(|| state.take_frame(Instant::now()));
        drop(state);
        if frame.is_some() {
            shared.wake_threads();
        }
        frame
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.change(|state| state.set_paused(paused));
    }

    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed;
        self.change(|state| state.set_speed(speed));
    }

    pub fn set_gain(&mut self, gain: f32) {
        self.gain = gain;
        if let Some(output) = &self.output {
            output.set_gain(gain);
        }
    }

    /// Jumps to a time. A quick seek lands on a keyframe nearby, and is ignored
    /// while the picture of the previous one is still on its way.
    pub fn seek(&mut self, target: f64, exact: bool) {
        self.change(|state| {
            let busy = state.video_packets.active && state.show_next && state.frames.is_empty();
            if !state.opened || (!exact && busy && !state.video_done) {
                return;
            }
            let last = if state.duration > 0.0 {
                state.duration
            } else {
                f64::MAX
            };
            state.request_seek(Seek {
                target: target.clamp(0.0, last),
                exact,
            });
        });
    }

    /// Shows the next picture while paused.
    pub fn step_forward(&mut self) {
        self.change(|state| {
            let Some(next) = state.frames.front().map(|f| f.position) else {
                return;
            };
            state.show_next = true;
            state.clock = clock::Clock::stopped(next);
            // Drop the sound that belongs to the pictures stepped over.
            while state.sound.front().is_some_and(|c| c.position < next) {
                state.sound.pop_front();
            }
        });
    }

    pub fn select_audio(&mut self, track: Option<usize>) {
        if self.output.is_none() {
            return;
        }
        self.change(|state| {
            let position = state.clock.at(Instant::now());
            state.audio_track = track;
            state.audio_packets.active = track.is_some();
            // Read again from here: the new track's data was skipped so far.
            state.request_seek(Seek {
                target: position,
                exact: true,
            });
        });
    }

    /// Adds a subtitle file as a track and returns the track's id.
    pub fn add_subtitles(&mut self, path: &Path) -> Result<usize, String> {
        let cues: Vec<Cue> = subtitles::read_file(path)?;
        let session = self.session.as_ref().ok_or("nothing is open")?;
        let id = FIRST_EXTERNAL_TRACK + self.external_tracks;
        self.external_tracks += 1;
        session.shared.lock().add_cues(id, cues);
        Ok(id)
    }

    pub fn subtitle(&self, track: usize) -> Option<String> {
        let state = self.session.as_ref()?.shared.lock();
        state.subtitle_at(track, state.clock.at(Instant::now()))
    }

    fn change(&self, action: impl FnOnce(&mut State)) {
        if let Some(session) = &self.session {
            action(&mut session.shared.lock());
            session.shared.wake_threads();
        }
    }

    /// Switches to the new default device after the old one was unplugged.
    fn replace_failed_output(&mut self) {
        let Some(old) = self.output.as_ref().filter(|o| o.failed()) else {
            return;
        };
        let rate = old.rate;
        self.output = None;
        // The file is being decoded for the old rate, so only that one fits.
        self.output = Output::open().ok().filter(|new| new.rate == rate);
        match (&self.output, &self.session) {
            (Some(output), Some(session)) => {
                output.set_gain(self.gain);
                output.set_source(Some(session.shared.clone()));
            }
            _ => self.change(|state| {
                state.audio_packets.active = false;
                state.audio_packets.clear();
                state.audio_track = None;
                state.sound.clear();
                state.start_clock();
            }),
        }
    }
}
