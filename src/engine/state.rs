//! Everything the engine's threads share, behind one lock.
//!
//! The threads form a pipeline: `demux` reads packets into queues, `audio` and
//! `video` decode them, then the sound card and the window take the results.
//! Every seek starts a new `generation`. Queues are emptied then, and a thread
//! that finishes work from an older generation throws that work away.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ffmpeg_next::Packet;

use super::clock::Clock;
use super::stretch::Sample;
use super::subtitles::Cue;
use super::video::VideoFrame;

/// Decoded pictures waiting to be shown.
pub const MAX_FRAMES: usize = 4;
/// Decoded sound waiting to be played, in real seconds.
pub const MAX_SOUND: f64 = 0.4;
/// Sound needed before playback starts.
const START_SOUND: f64 = 0.1;
const MIN_PACKETS: usize = 50;
const MAX_PACKET_BYTES: usize = 32 << 20;
/// Limit when one stream has far more data than the other.
const HARD_PACKET_BYTES: usize = 256 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Audio,
    Subtitle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub id: usize,
    pub kind: TrackKind,
    pub label: String,
}

pub struct SoundChunk {
    pub position: f64,
    pub speed: f64,
    pub samples: Vec<Sample>,
    /// How many of `samples` were played already.
    pub used: usize,
}

impl SoundChunk {
    fn position_now(&self, rate: u32) -> f64 {
        self.position + self.used as f64 * self.speed / f64::from(rate)
    }
}

#[derive(Default)]
pub struct PacketQueue {
    /// Whether anything reads this queue.
    pub active: bool,
    packets: VecDeque<Packet>,
    bytes: usize,
}

impl PacketQueue {
    pub fn push(&mut self, packet: Packet) {
        self.bytes += packet.size();
        self.packets.push_back(packet);
    }

    pub fn pop(&mut self) -> Option<Packet> {
        let packet = self.packets.pop_front()?;
        self.bytes -= packet.size();
        Some(packet)
    }

    pub fn clear(&mut self) {
        self.packets.clear();
        self.bytes = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seek {
    pub target: f64,
    /// Land on the exact time rather than on the nearest keyframe before it.
    pub exact: bool,
}

pub struct State {
    pub stop: bool,
    pub error: Option<String>,
    pub opened: bool,
    pub title: Option<String>,
    pub duration: f64,
    pub tracks: Vec<Track>,

    pub generation: u64,
    /// The seek that the reading thread has yet to carry out.
    pub seek: Option<Seek>,
    /// Playback begins here; decoders drop everything earlier. `None` until the
    /// first picture after a keyframe seek tells where that is.
    pub start: Option<f64>,

    pub audio_packets: PacketQueue,
    pub video_packets: PacketQueue,
    pub read_all: bool,

    pub frames: VecDeque<VideoFrame>,
    /// The first picture after a seek is shown at once, even when paused.
    pub show_next: bool,
    pub video_done: bool,

    pub sound: VecDeque<SoundChunk>,
    pub audio_track: Option<usize>,
    pub audio_done: bool,

    pub cues: Vec<(usize, Vec<Cue>)>,
    pub cover: Option<VideoFrame>,

    pub clock: Clock,
    pub speed: f64,
    pub paused: bool,
    /// Enough is decoded for playback to run.
    pub running: bool,
    pub ended: bool,
    /// Where the last decoded picture or sound stops.
    pub end_of_data: f64,
}

impl State {
    pub fn new(speed: f64, paused: bool) -> Self {
        Self {
            stop: false,
            error: None,
            opened: false,
            title: None,
            duration: 0.0,
            tracks: Vec::new(),
            generation: 0,
            seek: None,
            start: Some(0.0),
            audio_packets: PacketQueue::default(),
            video_packets: PacketQueue::default(),
            read_all: false,
            frames: VecDeque::new(),
            show_next: true,
            video_done: false,
            sound: VecDeque::new(),
            audio_track: None,
            audio_done: false,
            cues: Vec::new(),
            cover: None,
            clock: Clock::stopped(0.0),
            speed,
            paused,
            running: false,
            ended: false,
            end_of_data: 0.0,
        }
    }

    pub fn request_seek(&mut self, seek: Seek) {
        self.generation += 1;
        self.seek = Some(seek);
        self.start = seek.exact.then_some(seek.target);
        self.audio_packets.clear();
        self.video_packets.clear();
        self.read_all = false;
        self.frames.clear();
        self.show_next = true;
        self.video_done = false;
        self.sound.clear();
        self.audio_done = false;
        self.clock = Clock::stopped(seek.target);
        self.running = false;
        self.ended = false;
        self.end_of_data = 0.0;
    }

    /// Whether the reading thread can rest.
    pub fn queues_full(&self) -> bool {
        let queues = [&self.audio_packets, &self.video_packets];
        let active = || queues.iter().filter(|q| q.active);
        let bytes: usize = queues.iter().map(|q| q.bytes).sum();
        let starving = active().any(|q| q.packets.is_empty());
        active().all(|q| q.packets.len() >= MIN_PACKETS)
            || bytes >= HARD_PACKET_BYTES
            || (bytes >= MAX_PACKET_BYTES && !starving)
    }

    /// Queued sound in real seconds.
    pub fn sound_seconds(&self, rate: u32) -> f64 {
        let samples: usize = self.sound.iter().map(|c| c.samples.len() - c.used).sum();
        samples as f64 / f64::from(rate)
    }

    /// Lets playback run once both decoders have something to show.
    pub fn start_if_ready(&mut self, rate: u32) {
        if self.running || !self.opened || self.start.is_none() {
            return;
        }
        let video = !self.video_packets.active
            || self.video_done
            || !self.show_next
            || !self.frames.is_empty();
        let audio = !self.audio_packets.active
            || self.audio_done
            || self.sound_seconds(rate) >= START_SOUND;
        if video && audio {
            self.running = true;
            self.start_clock();
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            self.clock.stop(Instant::now());
        } else {
            self.start_clock();
        }
    }

    /// Starts the clock, unless there is sound. The sound card can take a while
    /// to begin, so in that case [`Self::mix`] starts it with the first sound.
    pub fn start_clock(&mut self) {
        if self.playing() && !self.audio_packets.active {
            self.clock.start(self.speed, Instant::now());
        }
    }

    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed;
        // With sound, the clock changes when the new sound is heard.
        if self.sound.is_empty() && self.playing() {
            self.clock.start(speed, Instant::now());
        }
    }

    pub fn playing(&self) -> bool {
        self.running && !self.paused && !self.ended
    }

    /// Fills the sound card's buffer. `heard` is when its first sample plays.
    pub fn mix(&mut self, output: &mut [Sample], rate: u32, gain: f32, heard: Instant) {
        output.fill([0.0; 2]);
        if !self.playing() || !self.audio_packets.active {
            return;
        }
        let Some(first) = self.sound.front() else {
            // Wait if everything ran dry, such as on a slow network. Sound that
            // merely ends before the picture must not stop the clock.
            if !self.audio_done
                && !self.read_all
                && self.audio_packets.is_empty()
                && self.frames.is_empty()
                && self.video_packets.is_empty()
            {
                self.clock.stop(Instant::now());
            } else if self.clock.is_stopped() {
                self.clock.start(self.speed, heard);
            }
            return;
        };
        // The sound starts later than the picture: stay silent until then.
        let buffer = output.len() as f64 / f64::from(rate);
        if first.position_now(rate) - self.clock.at(heard) > buffer.max(0.05) * first.speed {
            if self.clock.is_stopped() {
                self.clock.start(self.speed, heard);
            }
            return;
        }
        self.clock
            .follow(first.position_now(rate), heard, first.speed);

        let mut filled = 0;
        while filled < output.len() {
            let Some(chunk) = self.sound.front_mut() else {
                break;
            };
            let source = &chunk.samples[chunk.used..];
            let count = source.len().min(output.len() - filled);
            for (out, sample) in output[filled..].iter_mut().zip(&source[..count]) {
                *out = sample.map(|v| (v * gain).clamp(-1.0, 1.0));
            }
            filled += count;
            chunk.used += count;
            if chunk.used == chunk.samples.len() {
                self.sound.pop_front();
            }
        }
    }

    /// Takes the picture to show now, if it is time for a new one.
    pub fn take_frame(&mut self, now: Instant) -> Option<VideoFrame> {
        if self.show_next {
            let frame = self.frames.pop_front()?;
            self.show_next = false;
            return Some(frame);
        }
        if !self.playing() {
            return None;
        }
        let position = self.clock.at(now);
        let mut due = None;
        while self.frames.front().is_some_and(|f| f.position <= position) {
            due = self.frames.pop_front();
        }
        due
    }

    /// Drops pictures that nobody took, because the window is hidden.
    pub fn drop_late_frames(&mut self, now: Instant) -> bool {
        let limit = self.clock.at(now) - 0.5;
        let before = self.frames.len();
        while self.playing() && self.frames.front().is_some_and(|f| f.position < limit) {
            self.frames.pop_front();
        }
        self.frames.len() != before
    }

    /// Notices the end of the file. Returns true at the moment it ends.
    pub fn check_end(&mut self, now: Instant) -> bool {
        let video_over = !self.video_packets.active || (self.video_done && self.frames.is_empty());
        let audio_over = !self.audio_packets.active || (self.audio_done && self.sound.is_empty());
        // The last picture stays up for its own duration.
        let over = self.read_all && video_over && audio_over;
        if self.playing() && over && self.clock.at(now) >= self.end_of_data {
            self.ended = true;
            self.clock.stop(now);
            return true;
        }
        false
    }
}

pub struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    /// Wakes the window.
    notify: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    pub fn new(state: State, notify: Box<dyn Fn() + Send + Sync>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(state),
            changed: Condvar::new(),
            notify,
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        // A panic elsewhere leaves the plain data here usable.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn wait<'a>(&self, guard: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.wait_for(guard, Duration::from_millis(100))
    }

    pub fn wait_for<'a>(
        &self,
        guard: MutexGuard<'a, State>,
        limit: Duration,
    ) -> MutexGuard<'a, State> {
        match self.changed.wait_timeout(guard, limit) {
            Ok((guard, _)) => guard,
            Err(e) => e.into_inner().0,
        }
    }

    /// Tells the engine's threads that the state changed.
    pub fn wake_threads(&self) {
        self.changed.notify_all();
    }

    pub fn wake_window(&self) {
        (self.notify)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 1000;

    fn chunk(position: f64, count: usize, value: f32) -> SoundChunk {
        SoundChunk {
            position,
            speed: 1.0,
            samples: vec![[value; 2]; count],
            used: 0,
        }
    }

    fn with_sound() -> State {
        let mut state = State::new(1.0, false);
        state.opened = true;
        state.audio_packets.active = true;
        state
    }

    #[test]
    fn sound_starts_the_clock() {
        let mut state = with_sound();
        state.sound.push_back(chunk(0.0, 50, 0.5));
        state.start_if_ready(RATE);
        assert!(!state.running, "50 ms is not enough to start");
        state.sound.push_back(chunk(0.05, 100, 0.5));
        state.start_if_ready(RATE);
        assert!(state.playing() && state.clock.is_stopped());

        let heard = Instant::now();
        let mut out = [[1.0; 2]; 100];
        state.mix(&mut out, RATE, 0.5, heard);
        assert_eq!(out, [[0.25; 2]; 100]);
        assert!((state.clock.at(heard + Duration::from_millis(40)) - 0.04).abs() < 1e-6);
        // The second chunk was half used.
        assert!((state.sound_seconds(RATE) - 0.05).abs() < 1e-9);
    }

    #[test]
    fn late_sound_waits_for_its_time() {
        let mut state = with_sound();
        state.sound.push_back(chunk(1.0, 200, 0.5));
        state.start_if_ready(RATE);
        let start = Instant::now();
        let mut out = [[1.0; 2]; 20];
        state.mix(&mut out, RATE, 1.0, start);
        assert_eq!(out, [[0.0; 2]; 20]);
        state.mix(&mut out, RATE, 1.0, start + Duration::from_secs(1));
        assert_eq!(out, [[0.5; 2]; 20]);
    }

    #[test]
    fn pausing_silences_and_stops() {
        let mut state = with_sound();
        state.sound.push_back(chunk(0.0, 400, 0.5));
        state.start_if_ready(RATE);
        let mut out = [[1.0; 2]; 20];
        state.mix(&mut out, RATE, 1.0, Instant::now());
        state.set_paused(true);
        assert!(state.clock.is_stopped());
        state.mix(&mut out, RATE, 1.0, Instant::now());
        assert_eq!(out, [[0.0; 2]; 20]);
    }

    #[test]
    fn ends_after_the_last_sound() {
        let mut state = with_sound();
        state.sound.push_back(chunk(0.0, 200, 0.5));
        state.end_of_data = 0.2;
        state.start_if_ready(RATE);
        let start = Instant::now();
        state.mix(&mut [[0.0; 2]; 200], RATE, 1.0, start);
        assert!(
            !state.check_end(start + Duration::from_secs(1)),
            "more may come"
        );
        state.read_all = true;
        state.audio_done = true;
        assert!(!state.check_end(start + Duration::from_millis(100)));
        assert!(state.check_end(start + Duration::from_millis(250)));
        assert!(!state.playing());
    }
}
