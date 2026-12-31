//! Decodes sound and hands it to the sound card.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, FromSample, SampleFormat, SizedSample, StreamConfig};
use ffmpeg_next::format::sample::{Sample as Format, Type};
use ffmpeg_next::software::resampling;
use ffmpeg_next::{ChannelLayout, Error, Packet, codec, decoder, ffi, frame};

use super::demux::StreamInfo;
use super::state::{MAX_SOUND, Shared, SoundChunk};
use super::stretch::{Sample, Stretcher};

const PACKED_F32: Format = Format::F32(Type::Packed);
/// Timestamps that are off by less than this are rounding, not gaps.
const MAX_JITTER: f64 = 0.05;
/// How long to wait for the first picture to say where a seek landed.
/// Without a request for sound in this time, the sound card is given up on.
const DEVICE_PATIENCE: Duration = Duration::from_secs(3);
const START_PATIENCE: Duration = Duration::from_secs(2);

/// The connection to the sound card. It outlives the files played through it.
pub struct Output {
    _stream: cpal::Stream,
    pub rate: u32,
    source: Arc<Mutex<Option<Arc<Shared>>>>,
    gain: Arc<AtomicU32>,
    failed: Arc<AtomicBool>,
    last_request: Arc<Mutex<Instant>>,
}

impl Output {
    pub fn open() -> Result<Self, String> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("there is no sound device")?;
        let supported = device.default_output_config().map_err(|e| e.to_string())?;
        let format = supported.sample_format();
        let mut config = supported.config();
        // About 40 ms, so that pausing and volume changes are heard at once.
        config.buffer_size = BufferSize::Fixed(config.sample_rate / 25);
        Self::build(&device, config, format).or_else(|_| {
            config.buffer_size = BufferSize::Default;
            Self::build(&device, config, format)
        })
    }

    fn build(
        device: &cpal::Device,
        config: StreamConfig,
        format: SampleFormat,
    ) -> Result<Self, String> {
        match format {
            SampleFormat::F32 => Self::build_as::<f32>(device, config),
            SampleFormat::I16 => Self::build_as::<i16>(device, config),
            SampleFormat::I32 => Self::build_as::<i32>(device, config),
            SampleFormat::U8 => Self::build_as::<u8>(device, config),
            other => Err(format!("the sound format {other} is not supported")),
        }
    }

    fn build_as<T: SizedSample + FromSample<f32>>(
        device: &cpal::Device,
        config: StreamConfig,
    ) -> Result<Self, String> {
        let source: Arc<Mutex<Option<Arc<Shared>>>> = Arc::default();
        let gain = Arc::new(AtomicU32::new(1.0_f32.to_bits()));
        let failed = Arc::new(AtomicBool::new(false));
        let last_request = Arc::new(Mutex::new(Instant::now()));

        let channels = usize::from(config.channels);
        let rate = config.sample_rate;
        let mut buffer: Vec<Sample> = Vec::new();
        let (from, level, broken) = (source.clone(), gain.clone(), failed.clone());
        let request = last_request.clone();
        let mut reported = None;
        let callback = move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
            *request.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
            let times = info.timestamp();
            let delay = times.playback.saturating_duration_since(times.callback);
            buffer.clear();
            buffer.resize(data.len() / channels, [0.0; 2]);
            let source = from.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(shared) = source.as_ref() {
                let gain = f32::from_bits(level.load(Ordering::Relaxed));
                shared
                    .lock()
                    .mix(&mut buffer, rate, gain, Instant::now() + delay);
                shared.wake_threads();
            }
            drop(source);
            for (out, [left, right]) in data.chunks_mut(channels).zip(&buffer) {
                out.fill(T::from_sample(0.0));
                if let [l, r, ..] = out {
                    *l = T::from_sample(*left);
                    *r = T::from_sample(*right);
                } else {
                    out[0] = T::from_sample((left + right) * 0.5);
                }
            }
        };
        let stream = device
            .build_output_stream(
                config,
                callback,
                move |e| {
                    // Some errors repeat many times a second.
                    if reported.replace(e.kind()) != Some(e.kind()) {
                        eprintln!("Sound output: {e}");
                    }
                    if e.kind() == cpal::ErrorKind::DeviceNotAvailable {
                        broken.store(true, Ordering::Relaxed);
                    }
                },
                None,
            )
            .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Self {
            _stream: stream,
            rate,
            source,
            gain,
            failed,
            last_request,
        })
    }

    pub fn set_source(&self, source: Option<Arc<Shared>>) {
        *self.source.lock().unwrap_or_else(|e| e.into_inner()) = source;
    }

    pub fn set_gain(&self, gain: f32) {
        self.gain.store(gain.to_bits(), Ordering::Relaxed);
    }

    /// The device went away, for example because it was unplugged.
    pub fn failed(&self) -> bool {
        let last = *self.last_request.lock().unwrap_or_else(|e| e.into_inner());
        self.failed.load(Ordering::Relaxed) || last.elapsed() > DEVICE_PATIENCE
    }
}

enum Work {
    Decode(Packet),
    Finish,
}

/// The decoding thread. `streams` holds every audio track of the file.
pub fn decode(shared: &Shared, streams: &[StreamInfo], rate: u32) {
    let mut decoder: Option<TrackDecoder> = None;
    let mut current = None;
    let mut since = Instant::now();
    loop {
        let mut state = shared.lock();
        let work = loop {
            if state.stop {
                return;
            }
            let wanted = (state.generation, state.audio_track);
            if current != Some(wanted) {
                current = Some(wanted);
                since = Instant::now();
                let info = streams.iter().find(|s| Some(s.index) == wanted.1);
                match (&mut decoder, info) {
                    (Some(old), Some(info)) if old.info.index == info.index => old.reset(),
                    (_, info) => decoder = info.and_then(|i| TrackDecoder::new(i, rate)),
                }
                if decoder.is_none() && wanted.1.is_some() {
                    eprintln!("This audio track cannot be decoded");
                    state.audio_done = true;
                    state.start_if_ready(rate);
                }
            }
            let start_unknown = state.start.is_none()
                && state.video_packets.active
                && !state.video_done
                && since.elapsed() < START_PATIENCE;
            if decoder.is_some()
                && !state.audio_done
                && !start_unknown
                && state.sound_seconds(rate) < MAX_SOUND
            {
                if let Some(packet) = state.audio_packets.pop() {
                    break Work::Decode(packet);
                }
                if state.read_all {
                    break Work::Finish;
                }
            }
            state = shared.wait(state);
        };
        let speed = state.speed;
        let start = state.start;
        drop(state);
        shared.wake_threads();

        let Some(decoder) = decoder.as_mut() else {
            continue;
        };
        let finished = matches!(work, Work::Finish);
        let packet = match work {
            Work::Decode(packet) => Some(packet),
            Work::Finish => None,
        };
        let chunks = decoder.process(packet.as_ref(), speed, start.unwrap_or(f64::MIN));

        let mut state = shared.lock();
        if current != Some((state.generation, state.audio_track)) {
            continue;
        }
        for chunk in chunks {
            // Without a picture, the sound decides where a seek landed.
            if state.start.is_none() {
                state.start = Some(chunk.position);
                state.clock = super::clock::Clock::stopped(chunk.position);
            }
            let seconds = chunk.samples.len() as f64 * chunk.speed / f64::from(rate);
            state.end_of_data = state.end_of_data.max(chunk.position + seconds);
            state.sound.push_back(chunk);
        }
        if finished {
            state.audio_done = true;
            // Nothing at all came out after a seek past the end of the sound.
            if state.start.is_none() && !state.video_packets.active {
                state.start = Some(0.0);
            }
        }
        state.start_if_ready(rate);
        drop(state);
        shared.wake_threads();
    }
}

struct TrackDecoder {
    info: StreamInfo,
    decoder: decoder::Audio,
    resampler: Option<resampling::Context>,
    stretcher: Stretcher,
    rate: u32,
    /// Position right after the last decoded sample.
    next: Option<f64>,
}

impl TrackDecoder {
    fn new(info: &StreamInfo, rate: u32) -> Option<Self> {
        let context = codec::Context::from_parameters(info.parameters.clone()).ok()?;
        Some(Self {
            info: info.clone(),
            decoder: context.decoder().audio().ok()?,
            resampler: None,
            stretcher: Stretcher::new(rate),
            rate,
            next: None,
        })
    }

    fn reset(&mut self) {
        self.decoder.flush();
        self.resampler = None;
        self.stretcher.reset(self.stretcher.speed());
        self.next = None;
    }

    /// Decodes a packet, or what is left at the end of the file.
    fn process(&mut self, packet: Option<&Packet>, speed: f64, start: f64) -> Vec<SoundChunk> {
        // Damaged packets are skipped; the ones after them usually decode.
        let _ = match packet {
            Some(packet) => self.decoder.send_packet(packet),
            None => self.decoder.send_eof(),
        };
        if self.stretcher.speed() != speed {
            self.stretcher.reset(speed);
        }
        let mut chunks = Vec::new();
        let mut frame = frame::Audio::empty();
        while self.decoder.receive_frame(&mut frame).is_ok() {
            let position = match (frame.timestamp().map(|t| self.info.position(t)), self.next) {
                (Some(stamp), Some(next)) if (stamp - next).abs() < MAX_JITTER => next,
                (Some(stamp), _) => stamp,
                (None, next) => next.unwrap_or(0.0),
            };
            let Ok(samples) = self.resample(&mut frame) else {
                continue;
            };
            let rate = f64::from(self.rate);
            self.next = Some(position + samples.len() as f64 / rate);

            let skip = ((start - position) * rate).clamp(0.0, samples.len() as f64) as usize;
            let position = position + skip as f64 / rate;
            // The output begins with sound that was still in the stretcher.
            let begins = position - self.stretcher.pending() as f64 / rate;
            let samples = self.stretcher.process(&samples[skip..]);
            if !samples.is_empty() {
                chunks.push(SoundChunk {
                    position: begins,
                    speed,
                    samples,
                    used: 0,
                });
            }
        }
        chunks
    }

    /// Converts to stereo at the sound card's rate.
    fn resample(&mut self, frame: &mut frame::Audio) -> Result<Vec<Sample>, Error> {
        let layout = frame.channel_layout();
        // Simple files do not say what their channels are.
        if layout.bits() == 0 {
            frame.set_channel_layout(ChannelLayout::default(i32::from(frame.channels())));
        }
        let (format, layout, rate) = (frame.format(), frame.channel_layout(), frame.rate());
        // Mono is copied to both sides below, because FFmpeg would also make it
        // quieter.
        let mono = layout.channels() == 1;
        let target = if mono {
            ChannelLayout::MONO
        } else {
            ChannelLayout::STEREO
        };
        let fits = self.resampler.as_ref().is_some_and(|r| {
            let input = r.input();
            input.format == format && input.channel_layout == layout && input.rate == rate
        });
        if !fits {
            self.resampler = Some(resampling::Context::get(
                format, layout, rate, PACKED_F32, target, self.rate,
            )?);
        }
        let resampler = self.resampler.as_mut().ok_or(Error::Bug)?;
        let mut output = frame::Audio::empty();
        output.set_format(PACKED_F32);
        output.set_channel_layout(target);
        output.set_rate(self.rate);
        // SAFETY: both frames are valid. Called directly because the wrapper
        // allocates too little room when the rate goes up.
        let code = unsafe {
            ffi::swr_convert_frame(resampler.as_mut_ptr(), output.as_mut_ptr(), frame.as_ptr())
        };
        if code < 0 {
            return Err(Error::from(code));
        }
        if output.samples() == 0 {
            return Ok(Vec::new());
        }
        if mono {
            return Ok(output.plane::<f32>(0).iter().map(|&v| [v, v]).collect());
        }
        Ok(output
            .plane::<(f32, f32)>(0)
            .iter()
            .map(|&(left, right)| [left, right])
            .collect())
    }
}
