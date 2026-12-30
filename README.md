# Vid Player

A desktop video and audio player written in Rust. [mpv](https://mpv.io) decodes
and plays the files, and [egui](https://github.com/emilk/egui) draws the window.

- Plays nearly every format (MP4, MKV, WebM, AVI, MP3, FLAC and more)
- Seek bar, volume up to 130%, speed control, frame stepping, full screen
- Playlist, drag and drop, whole folders
- Audio track and subtitle selection; matching `.srt` files load by themselves

## Run it

You need [Rust](https://rustup.rs) 1.95 or newer, and libmpv version 2, which is loaded when
the player starts:

| System | Getting libmpv |
| --- | --- |
| Windows | Put `libmpv-2.dll` next to `vidplayer.exe` ([download the `mpv-dev-x86_64` archive](https://sourceforge.net/projects/mpv-player-windows/files/libmpv/)) |
| Debian, Ubuntu | `sudo apt install libmpv2` |
| Fedora | `sudo dnf install mpv-libs` |
| Arch | `sudo pacman -S mpv` |
| macOS | `brew install mpv` |

```sh
cargo run --release -- video.mp4
```

The program is built at `target/release/vidplayer`. On Windows, that folder is
where `libmpv-2.dll` goes. Any mpv option can be passed too, such as
`--hwdec=no`.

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

## Code

- `src/mpv.rs`: the libmpv bindings
- `src/player.rs`: playback state and actions
- `src/video.rs`: draws mpv's picture into a texture
- `src/app.rs`, `src/icons.rs`: the interface

Run the tests with `cargo test`.
