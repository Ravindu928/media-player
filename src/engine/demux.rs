//! Opens a file and reads it into the packet queues.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Instant;

use ffmpeg_next::codec::{Parameters, packet::Mut as _};
use ffmpeg_next::format::context::Input;
use ffmpeg_next::format::stream::Disposition;
use ffmpeg_next::{DictionaryRef, Error, Packet, Rational, Stream, ffi, format, media};

use super::state::{Seek, Shared, Track, TrackKind};
use super::subtitles::SubtitleReader;
use super::{audio, video};

/// What a decoder needs to know about its stream.
#[derive(Clone)]
pub struct StreamInfo {
    pub index: usize,
    pub parameters: Parameters,
    pub time_base: f64,
    /// The file's first timestamp, which counts as 0:00.
    pub origin: f64,
    pub frame_duration: f64,
}

impl StreamInfo {
    fn new(stream: &Stream<'_>, origin: f64) -> Self {
        let fps = f64::from(stream.avg_frame_rate());
        Self {
            index: stream.index(),
            parameters: stream.parameters(),
            time_base: f64::from(stream.time_base()),
            origin,
            frame_duration: if fps.is_finite() && fps > 0.0 {
                1.0 / fps
            } else {
                0.04
            },
        }
    }

    /// For streams whose timestamps start at zero.
    pub fn standalone(stream: &Stream<'_>) -> Self {
        Self::new(stream, 0.0)
    }

    /// Converts a timestamp of this stream to seconds from the start.
    pub fn position(&self, timestamp: i64) -> f64 {
        timestamp as f64 * self.time_base - self.origin
    }

    pub fn time_base_rational(&self) -> Rational {
        Rational::from(self.time_base)
    }
}

/// Runs until the state says to stop. `rate` is the sound card's sample rate,
/// or `None` when there is no sound output.
pub fn run(shared: &Arc<Shared>, path: &str, rate: Option<u32>, cancelled: Arc<AtomicBool>) {
    let input = format::input_with_interrupt(path, move || cancelled.load(Ordering::Relaxed));
    let result = input.and_then(|input| Reader::open(shared, input, rate));
    match result {
        Ok(mut reader) => reader.run(),
        Err(e) => {
            shared.lock().error = Some(e.to_string());
            shared.wake_window();
        }
    }
}

struct Reader<'a> {
    shared: &'a Arc<Shared>,
    input: Input,
    video: Option<usize>,
    subtitles: Vec<SubtitleReader>,
    origin: f64,
    rate: u32,
}

impl<'a> Reader<'a> {
    fn open(shared: &'a Arc<Shared>, input: Input, rate: Option<u32>) -> Result<Self, Error> {
        let start_time = unsafe { (*input.as_ptr()).start_time };
        let origin = if start_time == ffi::AV_NOPTS_VALUE {
            0.0
        } else {
            start_time as f64 / f64::from(ffi::AV_TIME_BASE)
        };

        let is_cover = |s: &Stream<'_>| s.disposition().contains(Disposition::ATTACHED_PIC);
        let video = input
            .streams()
            .best(media::Type::Video)
            .filter(|s| !is_cover(s))
            .map(|s| StreamInfo::new(&s, origin));
        let cover = input
            .streams()
            .find(is_cover)
            .and_then(|s| video::decode_cover(&s));
        let audio: Vec<StreamInfo> = input
            .streams()
            .filter(|s| s.parameters().medium() == media::Type::Audio)
            .map(|s| StreamInfo::new(&s, origin))
            .collect();
        if video.is_none() && audio.is_empty() && cover.is_none() {
            return Err(Error::StreamNotFound);
        }
        let first_audio = input.streams().best(media::Type::Audio).map(|s| s.index());

        let mut tracks = Vec::new();
        let mut subtitles = Vec::new();
        for stream in input.streams() {
            let kind = match stream.parameters().medium() {
                media::Type::Audio => TrackKind::Audio,
                media::Type::Subtitle => {
                    let info = StreamInfo::new(&stream, origin);
                    // Picture subtitles, as on discs, are not supported.
                    let Some(reader) = SubtitleReader::new(info, false) else {
                        continue;
                    };
                    subtitles.push(reader);
                    TrackKind::Subtitle
                }
                _ => continue,
            };
            let number = tracks.iter().filter(|t: &&Track| t.kind == kind).count() + 1;
            tracks.push(Track {
                id: stream.index(),
                kind,
                label: track_label(number, &stream),
            });
        }

        let title = input.metadata().get("title").map(str::to_owned);
        let has_video = video.is_some();
        {
            let mut state = shared.lock();
            state.opened = true;
            state.title = title.filter(|t| !t.trim().is_empty());
            state.duration = (input.duration() as f64 / f64::from(ffi::AV_TIME_BASE)).max(0.0);
            state.tracks = tracks;
            state.cover = cover;
            state.video_packets.active = has_video;
            state.audio_track = first_audio.filter(|_| rate.is_some());
            state.audio_packets.active = state.audio_track.is_some();
        }
        let video_index = video.as_ref().map(|v| v.index);
        if let Some(video) = video {
            let shared = shared.clone();
            thread::spawn(move || video::run(&shared, &video, rate.unwrap_or(48_000)));
        }
        if let (Some(rate), false) = (rate, audio.is_empty()) {
            let shared = shared.clone();
            thread::spawn(move || audio::decode(&shared, &audio, rate));
        }
        shared.wake_window();
        Ok(Self {
            shared,
            input,
            video: video_index,
            subtitles,
            origin,
            rate: rate.unwrap_or(48_000),
        })
    }

    fn run(&mut self) {
        let mut generation = 0;
        loop {
            let mut state = self.shared.lock();
            let seek = loop {
                if state.stop {
                    return;
                }
                let now = Instant::now();
                if state.drop_late_frames(now) {
                    self.shared.wake_threads();
                }
                if state.check_end(now) {
                    self.shared.wake_window();
                }
                if let Some(seek) = state.seek.take() {
                    generation = state.generation;
                    break Some(seek);
                }
                if !state.read_all && !state.queues_full() {
                    break None;
                }
                state = self.shared.wait(state);
            };
            drop(state);

            if let Some(seek) = seek {
                self.seek(seek);
                continue;
            }
            self.read_packet(generation);
        }
    }

    fn seek(&mut self, seek: Seek) {
        let timestamp = ((seek.target + self.origin) * f64::from(ffi::AV_TIME_BASE)) as i64;
        // Land before the target, so that nothing is missing. Some files have no
        // keyframe before it; then take the nearest one.
        if self.input.seek(timestamp, ..timestamp).is_err()
            && let Err(e) = self.input.seek(timestamp, ..)
        {
            eprintln!("Could not seek: {e}");
        }
    }

    fn read_packet(&mut self, generation: u64) {
        let mut packet = Packet::empty();
        let result = packet.read(&mut self.input);
        if result.is_ok()
            && let Some(reader) = self
                .subtitles
                .iter_mut()
                .find(|r| r.index() == packet.stream())
        {
            let cues = reader.read(&packet);
            let index = reader.index();
            self.shared.lock().add_cues(index, cues);
            return;
        }

        let mut state = self.shared.lock();
        if state.generation != generation {
            return;
        }
        match result {
            Ok(()) => {
                let index = packet.stream();
                if Some(index) == self.video {
                    state.video_packets.push(packet);
                } else if Some(index) == state.audio_track {
                    state.audio_packets.push(packet);
                } else {
                    return;
                }
            }
            // One damaged packet; the next may be fine.
            Err(Error::InvalidData) => return,
            Err(e) => {
                if e != Error::Eof && e != Error::Exit {
                    eprintln!("Reading stopped: {e}");
                }
                state.read_all = true;
                state.start_if_ready(self.rate);
            }
        }
        self.shared.wake_threads();
    }
}

fn track_label(number: usize, stream: &Stream<'_>) -> String {
    let metadata: DictionaryRef<'_> = stream.metadata();
    let codec = stream.parameters().id().name();
    let details: Vec<&str> = [metadata.get("title"), metadata.get("language"), Some(codec)]
        .into_iter()
        .flatten()
        .filter(|v| !v.is_empty() && *v != "und")
        .collect();
    format!("{number}: {}", details.join(", "))
}

/// Reads the picture that music files carry along.
pub fn attached_picture(stream: &Stream<'_>) -> Option<Packet> {
    let mut packet = Packet::empty();
    // SAFETY: attached_pic is valid for as long as the stream; the reference
    // that is taken here keeps its data alive.
    let code = unsafe { ffi::av_packet_ref(packet.as_mut_ptr(), &(*stream.as_ptr()).attached_pic) };
    (code >= 0 && packet.size() > 0).then_some(packet)
}
