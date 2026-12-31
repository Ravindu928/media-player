//! Decodes pictures.

use std::time::Instant;

use ffmpeg_next::codec::{self, discard::Discard};
use ffmpeg_next::format::Pixel;
use ffmpeg_next::frame::{self, side_data};
use ffmpeg_next::software::scaling::{self, Flags};
use ffmpeg_next::util::color;
use ffmpeg_next::{Error, Packet, Stream, decoder, ffi, threading};

use super::clock::Clock;
use super::demux::{StreamInfo, attached_picture};
use super::state::{MAX_FRAMES, Shared};

/// Further behind than this, pictures that no others depend on are skipped.
const MAX_LAG: f64 = 0.15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
    Bt2020,
}

/// A picture as three 8-bit planes: brightness and two of color.
pub struct VideoFrame {
    pub position: f64,
    pub duration: f64,
    pub picture: frame::Video,
    /// Width of one pixel divided by its height.
    pub pixel_aspect: f32,
    /// Clockwise quarter turns needed to show it upright.
    pub quarter_turns: u8,
    pub matrix: Matrix,
    pub full_range: bool,
    /// Encoded for HDR screens with the PQ curve.
    pub hdr: bool,
}

impl VideoFrame {
    /// Width divided by height, as shown.
    pub fn aspect(&self) -> f32 {
        let aspect =
            self.picture.width() as f32 * self.pixel_aspect / self.picture.height().max(1) as f32;
        if self.quarter_turns % 2 == 1 {
            1.0 / aspect
        } else {
            aspect
        }
    }
}

struct PictureDecoder {
    info: StreamInfo,
    decoder: decoder::Video,
    scaler: Option<scaling::Context>,
    next: f64,
}

impl PictureDecoder {
    fn new(info: &StreamInfo) -> Result<Self, Error> {
        let mut context = codec::Context::from_parameters(info.parameters.clone())?;
        context.set_threading(threading::Config {
            kind: threading::Type::Frame,
            count: 0,
        });
        // SAFETY: a plain field of a context that we own. Codecs that cannot
        // decode several pictures at once may still split up each one.
        unsafe {
            (*context.as_mut_ptr()).thread_type = ffi::FF_THREAD_FRAME | ffi::FF_THREAD_SLICE
        };
        Ok(Self {
            info: info.clone(),
            decoder: context.decoder().video()?,
            scaler: None,
            next: 0.0,
        })
    }

    fn receive(&mut self) -> Option<VideoFrame> {
        loop {
            let mut picture = frame::Video::empty();
            self.decoder.receive_frame(&mut picture).ok()?;
            match self.describe(picture) {
                Ok(frame) => return Some(frame),
                Err(e) => eprintln!("Skipped a picture: {e}"),
            }
        }
    }

    fn describe(&mut self, picture: frame::Video) -> Result<VideoFrame, Error> {
        let position = picture
            .timestamp()
            .map_or(self.next, |t| self.info.position(t));
        let seconds = picture.duration() as f64 * self.info.time_base;
        let duration = if seconds > 0.0 {
            seconds
        } else {
            self.info.frame_duration
        };
        self.next = position + duration;

        let aspect = f64::from(picture.aspect_ratio()) as f32;
        let quarter_turns = picture
            .side_data(side_data::Type::DisplayMatrix)
            .map_or(0, |data| quarter_turns(data.data()));
        let mut matrix = match picture.color_space() {
            color::Space::BT709 => Matrix::Bt709,
            color::Space::BT2020NCL | color::Space::BT2020CL => Matrix::Bt2020,
            color::Space::BT470BG | color::Space::SMPTE170M | color::Space::FCC => Matrix::Bt601,
            // Unmarked files follow the convention of their size.
            _ if picture.height() >= 720 => Matrix::Bt709,
            _ => Matrix::Bt601,
        };
        let hdr =
            picture.color_transfer_characteristic() == color::TransferCharacteristic::SMPTE2084;
        let format = picture.format();
        let old_full_range = matches!(format, Pixel::YUVJ420P | Pixel::YUVJ422P | Pixel::YUVJ444P);
        let mut full_range = old_full_range || picture.color_range() == color::Range::JPEG;

        let ready =
            old_full_range || matches!(format, Pixel::YUV420P | Pixel::YUV422P | Pixel::YUV444P);
        let picture = if ready {
            picture
        } else {
            let is_rgb = is_rgb(format);
            if is_rgb {
                // The conversion below produces these.
                (matrix, full_range) = (Matrix::Bt601, false);
            }
            self.convert(
                &picture,
                if is_rgb {
                    Pixel::YUV444P
                } else {
                    Pixel::YUV420P
                },
            )?
        };
        Ok(VideoFrame {
            position,
            duration,
            picture,
            pixel_aspect: if aspect.is_finite() && aspect > 0.0 {
                aspect
            } else {
                1.0
            },
            quarter_turns,
            matrix,
            full_range,
            hdr,
        })
    }

    /// Turns rare formats into one that the graphics card code knows.
    fn convert(&mut self, picture: &frame::Video, to: Pixel) -> Result<frame::Video, Error> {
        let (format, width, height) = (picture.format(), picture.width(), picture.height());
        let fits = self.scaler.as_ref().is_some_and(|s| {
            let input = s.input();
            (input.format, input.width, input.height) == (format, width, height)
        });
        if !fits {
            self.scaler = Some(scaling::Context::get(
                format,
                width,
                height,
                to,
                width,
                height,
                Flags::BILINEAR | Flags::ACCURATE_RND,
            )?);
        }
        let mut output = frame::Video::empty();
        self.scaler
            .as_mut()
            .ok_or(Error::Bug)?
            .run(picture, &mut output)?;
        Ok(output)
    }
}

fn is_rgb(format: Pixel) -> bool {
    // SAFETY: the descriptor is a static table entry.
    unsafe {
        let descriptor = ffi::av_pix_fmt_desc_get(format.into());
        let rgb_like = (ffi::AV_PIX_FMT_FLAG_RGB | ffi::AV_PIX_FMT_FLAG_PAL) as u64;
        !descriptor.is_null() && (*descriptor).flags & rgb_like != 0
    }
}

/// Reads the rotation that phones store with their videos: a 3 by 3 matrix of
/// 32-bit integers, whose first two entries hold the angle.
fn quarter_turns(matrix: &[u8]) -> u8 {
    let entry = |i: usize| {
        let bytes = matrix.get(i * 4..i * 4 + 4)?;
        Some(f64::from(i32::from_ne_bytes(bytes.try_into().ok()?)))
    };
    let (Some(a), Some(b)) = (entry(0), entry(1)) else {
        return 0;
    };
    let turns = b.atan2(a) / std::f64::consts::FRAC_PI_2;
    turns.round().rem_euclid(4.0) as u8
}

pub fn decode_cover(stream: &Stream<'_>) -> Option<VideoFrame> {
    let packet = attached_picture(stream)?;
    let mut decoder = PictureDecoder::new(&StreamInfo::standalone(stream)).ok()?;
    decoder.decoder.send_packet(&packet).ok()?;
    decoder.decoder.send_eof().ok()?;
    decoder.receive()
}

enum Work {
    Decode(Packet),
    Finish,
}

/// The decoding thread.
pub fn run(shared: &Shared, info: &StreamInfo, rate: u32) {
    let mut decoder = match PictureDecoder::new(info) {
        Ok(decoder) => decoder,
        Err(e) => {
            let mut state = shared.lock();
            // Play the sound alone, if there is any.
            state.video_packets.active = false;
            state.video_packets.clear();
            state.start.get_or_insert(0.0);
            state.error = Some(format!("the video cannot be decoded ({e})"));
            state.start_if_ready(rate);
            drop(state);
            shared.wake_threads();
            shared.wake_window();
            return;
        }
    };
    let mut generation = 0;
    // The last picture before the target of a seek, in case none follows.
    let mut spare = None;
    let mut delivered = false;
    loop {
        let mut state = shared.lock();
        let work = loop {
            if state.stop {
                return;
            }
            if state.generation != generation {
                generation = state.generation;
                decoder.decoder.flush();
                spare = None;
                delivered = false;
            }
            if !state.video_done {
                if let Some(packet) = state.video_packets.pop() {
                    break Work::Decode(packet);
                }
                if state.read_all {
                    break Work::Finish;
                }
            }
            state = shared.wait(state);
        };
        let start = state.start;
        let lag = if state.playing() {
            state.clock.at(Instant::now()) - decoder.next
        } else {
            0.0
        };
        drop(state);
        shared.wake_threads();

        decoder.decoder.skip_frame(if lag > MAX_LAG {
            Discard::NonReference
        } else {
            Discard::Default
        });
        let finished = matches!(work, Work::Finish);
        // Damaged packets are skipped; the ones after them usually decode.
        let _ = match work {
            Work::Decode(packet) => decoder.decoder.send_packet(&packet),
            Work::Finish => decoder.decoder.send_eof(),
        };

        let mut current = true;
        while current && let Some(frame) = decoder.receive() {
            if start.is_some_and(|s| frame.position + frame.duration <= s + 1e-4) {
                spare = Some(frame);
                continue;
            }
            current = deliver(shared, frame, generation, rate);
            delivered = true;
        }
        if finished && current {
            if let Some(frame) = spare.take().filter(|_| !delivered) {
                deliver(shared, frame, generation, rate);
            }
            let mut state = shared.lock();
            if state.generation == generation {
                state.video_done = true;
                state.start.get_or_insert(0.0);
                state.start_if_ready(rate);
            }
            drop(state);
            shared.wake_threads();
        }
    }
}

/// Queues a picture once there is room. False if a seek made it useless.
fn deliver(shared: &Shared, frame: VideoFrame, generation: u64, rate: u32) -> bool {
    let mut state = shared.lock();
    while !state.stop && state.generation == generation && state.frames.len() >= MAX_FRAMES {
        state = shared.wait(state);
    }
    if state.stop || state.generation != generation {
        return false;
    }
    if state.start.is_none() {
        state.start = Some(frame.position);
        state.clock = Clock::stopped(frame.position);
    }
    state.end_of_data = state.end_of_data.max(frame.position + frame.duration);
    state.frames.push_back(frame);
    state.start_if_ready(rate);
    // Otherwise the window already knows when to come back.
    let window_waits = state.frames.len() == 1;
    drop(state);
    shared.wake_threads();
    if window_waits {
        shared.wake_window();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_rotation() {
        let matrix = |a: i32, b: i32| -> Vec<u8> {
            [a, b, 0, -b, a, 0, 0, 0, 1 << 30]
                .iter()
                .flat_map(|v| v.to_ne_bytes())
                .collect()
        };
        assert_eq!(quarter_turns(&matrix(65536, 0)), 0);
        assert_eq!(quarter_turns(&matrix(0, 65536)), 1);
        assert_eq!(quarter_turns(&matrix(-65536, 0)), 2);
        assert_eq!(quarter_turns(&matrix(0, -65536)), 3);
        assert_eq!(quarter_turns(&[]), 0);
    }
}
