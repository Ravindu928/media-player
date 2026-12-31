# Vid Player

A desktop video and audio player written in Rust, with its own playback engine.

FFmpeg's libraries read the files and decode the formats. The engine does the
rest: buffering, keeping picture and sound together, seeking, changing speed
without changing pitch, volume, subtitles, and drawing the picture with OpenGL.
[egui](https://github.com/emilk/egui) draws the window.

- Plays nearly every format (MP4, MKV, WebM, AVI, MP3, FLAC and more)
- Seek bar, volume up to 130%, speed control, frame stepping, full screen
- Playlist, drag and drop, whole folders
- Audio track and subtitle selection; matching `.srt` files load by themselves

## Run it

You need [Rust](https://rustup.rs) 1.95 or newer and a few libraries:

| System | Command |
| --- | --- |
| Debian, Ubuntu | `sudo apt install build-essential pkg-config libclang-dev libasound2-dev libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev` |
| Fedora | `sudo dnf install gcc pkgconf clang-devel alsa-lib-devel ffmpeg-free-devel` |
| Arch | `sudo pacman -S base-devel clang alsa-lib ffmpeg` |

```sh
cargo run --release -- video.mp4
```

The program is built at `target/release/vidplayer`. Developed and tested on
Linux.

## Shortcuts

| Key | Action |
| --- | --- |
| Space, K | Play or pause |
| Left, Right | Back or forward 5 seconds |
| J, L | Back or forward 10 seconds |
| Up, Down, mouse wheel | Volume |
| M | Mute |
| F, double-click | Full screen (Esc leaves) |
| [ and ] | Slower or faster |
| , and . | Previous or next frame |
| P and N | Previous or next file |
| T | Playlist |
| O | Open files |
| ? | Show the shortcuts |

## Not supported yet

- Decoding on the graphics card, so 4K video needs a fast processor
- Subtitles made of pictures, as on DVDs and Blu-rays, and subtitle styling
- Deinterlacing

## Code

- `src/engine/`: the playback engine
  - `demux.rs` reads the file into packet queues
  - `video.rs` and `audio.rs` decode them, each on its own thread
  - `state.rs` holds what the threads share, and mixes the sound
  - `clock.rs` keeps the time that picture and sound follow
  - `stretch.rs` changes the speed of sound
  - `subtitles.rs` reads subtitles
- `src/player.rs`: the playlist and the actions of the interface
- `src/video.rs`: draws pictures on the graphics card
- `src/app.rs`, `src/icons.rs`, `src/fonts.rs`: the interface

Run the tests with `cargo test`.
