//! Text subtitles, from inside the video or from a file of their own.

use std::path::{Path, PathBuf};

use ffmpeg_next::codec::{self, decoder, subtitle::Rect};
use ffmpeg_next::{Dictionary, Packet, Subtitle, ffi, format, media};

use super::demux::StreamInfo;
use super::state::State;

pub const EXTENSIONS: &[&str] = &["srt", "ass", "ssa", "vtt"];
/// Used when a subtitle does not say how long it stays.
const DEFAULT_SECONDS: f64 = 4.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

pub struct SubtitleReader {
    info: StreamInfo,
    decoder: decoder::Subtitle,
}

impl SubtitleReader {
    /// `None` if the format is unknown or made of pictures.
    pub fn new(info: StreamInfo, legacy_encoding: bool) -> Option<Self> {
        // SAFETY: the descriptor is a static table entry.
        let is_text = unsafe {
            let descriptor = ffi::avcodec_descriptor_get(info.parameters.id().into());
            !descriptor.is_null() && (*descriptor).props & ffi::AV_CODEC_PROP_TEXT_SUB != 0
        };
        if !is_text {
            return None;
        }
        let mut context = codec::Context::from_parameters(info.parameters.clone()).ok()?;
        // SAFETY: a plain field of a context that we own.
        unsafe { (*context.as_mut_ptr()).pkt_timebase = info.time_base_rational().into() };
        let mut options = Dictionary::new();
        if legacy_encoding {
            options.set("sub_charenc", "CP1252");
        }
        let codec = decoder::find(info.parameters.id())?;
        let decoder = context
            .decoder()
            .open_as_with(codec, options)
            .ok()?
            .subtitle()
            .ok()?;
        Some(Self { info, decoder })
    }

    pub fn index(&self) -> usize {
        self.info.index
    }

    pub fn read(&mut self, packet: &Packet) -> Vec<Cue> {
        let mut subtitle = Subtitle::new();
        let Some(timestamp) = packet.pts() else {
            return Vec::new();
        };
        if !matches!(self.decoder.decode(packet, &mut subtitle), Ok(true)) {
            return Vec::new();
        }
        let base = self.info.position(timestamp);
        let seconds = packet.duration() as f64 * self.info.time_base;
        let shown_until = f64::from(subtitle.end()) / 1000.0;
        let end = if seconds > 0.0 {
            base + seconds
        } else if subtitle.end() > 0 && subtitle.end() != u32::MAX {
            base + shown_until
        } else {
            base + DEFAULT_SECONDS
        };
        let cues = subtitle
            .rects()
            .filter_map(|rect| match rect {
                Rect::Ass(ass) => Some(plain_text(ass.get())),
                Rect::Text(text) => Some(text.get().to_owned()),
                _ => None,
            })
            .filter(|text| !text.is_empty())
            .map(|text| Cue {
                start: base + f64::from(subtitle.start()) / 1000.0,
                end,
                text,
            })
            .collect();
        // SAFETY: frees what the decoder put in; the wrapper does not.
        unsafe { ffi::avsubtitle_free(subtitle.as_mut_ptr()) };
        cues
    }
}

impl State {
    /// Adds subtitles, skipping those read before an earlier seek.
    pub fn add_cues(&mut self, track: usize, cues: Vec<Cue>) {
        let list = match self.cues.iter().position(|(id, _)| *id == track) {
            Some(i) => &mut self.cues[i].1,
            None => {
                self.cues.push((track, Vec::new()));
                &mut self.cues.last_mut().expect("just added").1
            }
        };
        for cue in cues {
            if !list.contains(&cue) {
                list.push(cue);
            }
        }
    }

    pub fn subtitle_at(&self, track: usize, position: f64) -> Option<String> {
        let (_, cues) = self.cues.iter().find(|(id, _)| *id == track)?;
        let lines: Vec<&str> = cues
            .iter()
            .filter(|c| c.start <= position && position < c.end)
            .map(|c| c.text.as_str())
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

/// Reads a whole subtitle file.
pub fn read_file(path: &Path) -> Result<Vec<Cue>, String> {
    let read = |legacy: bool| -> Result<Vec<Cue>, String> {
        let mut input = format::input(path).map_err(|e| e.to_string())?;
        let stream = input
            .streams()
            .best(media::Type::Subtitle)
            .ok_or("there are no subtitles in it")?;
        let info = StreamInfo::standalone(&stream);
        let mut reader = SubtitleReader::new(info, legacy).ok_or("unknown subtitle format")?;
        let mut cues = Vec::new();
        while let Some((_, packet)) = input.packets().next() {
            cues.extend(reader.read(&packet));
        }
        Ok(cues)
    };
    // FFmpeg rejects text that is not UTF-8, which many old files are not.
    let utf8 = std::fs::read(path).is_ok_and(|bytes| std::str::from_utf8(&bytes).is_ok());
    let cues = if utf8 {
        read(false)?
    } else {
        read(true).or_else(|_| read(false))?
    };
    if cues.is_empty() {
        return Err("no subtitles could be read".into());
    }
    Ok(cues)
}

/// Finds `movie.srt` or `movie.en.srt` next to `movie.mp4`.
pub fn files_beside(media: &Path) -> Vec<PathBuf> {
    let (Some(folder), Some(stem)) = (media.parent(), media.file_stem().and_then(|s| s.to_str()))
    else {
        return Vec::new();
    };
    let folder = if folder.as_os_str().is_empty() {
        Path::new(".")
    } else {
        folder
    };
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_subtitle(path) && belongs_to(path, stem))
        .collect();
    files.sort();
    files
}

fn belongs_to(subtitle: &Path, media_stem: &str) -> bool {
    subtitle
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix(media_stem))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

pub fn is_subtitle(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.contains(&e.to_lowercase().as_str()))
}

/// Extracts the words from an ASS event, which is what FFmpeg turns every text
/// subtitle into: eight comma-separated fields, then text with `{\styles}`.
fn plain_text(event: &str) -> String {
    let text = event.splitn(9, ',').nth(8).unwrap_or(event);
    let mut plain = String::new();
    let mut rest = text;
    let mut drawing = false;
    while !rest.is_empty() {
        if let Some(end) = rest.starts_with('{').then(|| rest.find('}')).flatten() {
            let tags = &rest[1..end];
            // \p1 starts a vector drawing, which would read as gibberish.
            for tag in tags.split('\\') {
                if let Some(level) = tag.strip_prefix('p').and_then(|n| n.parse::<u32>().ok()) {
                    drawing = level > 0;
                }
            }
            rest = &rest[end + 1..];
            continue;
        }
        let (piece, length) = if rest.starts_with("\\N") || rest.starts_with("\\n") {
            ('\n', 2)
        } else if rest.starts_with("\\h") {
            (' ', 2)
        } else {
            let c = rest.chars().next().expect("rest is not empty");
            (c, c.len_utf8())
        };
        if !drawing {
            plain.push(piece);
        }
        rest = &rest[length..];
    }
    plain.trim().replace('\r', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_styling() {
        let event = r"0,0,Default,,0,0,0,,{\i1}Hello, you{\i0}\Nsecond\hline";
        assert_eq!(plain_text(event), "Hello, you\nsecond line");
        assert_eq!(
            plain_text(r"0,0,D,,0,0,0,,{\p1}m 0 0 l 9 9{\p0}Text"),
            "Text"
        );
        assert_eq!(plain_text("0,0,D,,0,0,0,,an {open brace"), "an {open brace");
    }

    #[test]
    fn matches_files_by_name() {
        assert!(belongs_to(Path::new("/a/movie.srt"), "movie"));
        assert!(belongs_to(Path::new("/a/movie.en.srt"), "movie"));
        assert!(!belongs_to(Path::new("/a/movie2.srt"), "movie"));
        assert!(is_subtitle(Path::new("/a/b.SRT")));
        assert!(!is_subtitle(Path::new("/a/b.mkv")));
    }

    #[test]
    fn finds_and_deduplicates_cues() {
        let cue = |start: f64, text: &str| Cue {
            start,
            end: start + 2.0,
            text: text.into(),
        };
        let mut state = State::new(1.0, false);
        state.add_cues(3, vec![cue(1.0, "a"), cue(2.0, "b")]);
        state.add_cues(3, vec![cue(1.0, "a")]);
        assert_eq!(state.subtitle_at(3, 0.5), None);
        assert_eq!(state.subtitle_at(3, 1.5).as_deref(), Some("a"));
        assert_eq!(state.subtitle_at(3, 2.5).as_deref(), Some("a\nb"));
        assert_eq!(state.subtitle_at(4, 1.5), None);
    }
}
