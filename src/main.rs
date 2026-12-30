// Do not open a console window next to the player on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod icons;
mod mpv;
mod player;
mod video;

use eframe::egui;

const HELP: &str = "\
Usage: vidplayer [--mpv-option=value ...] [file, folder or URL ...]

Any mpv option can be passed, for example --hwdec=no or --sub-scale=1.5";

fn main() -> eframe::Result {
    let (options, files) = split_args(std::env::args().skip(1));
    if options.iter().any(|(name, _)| name == "help") {
        println!("{HELP}");
        return Ok(());
    }

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Vid Player")
            .with_app_id("vidplayer")
            .with_inner_size([960.0, 600.0])
            .with_min_inner_size([480.0, 300.0])
            .with_drag_and_drop(true),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "Vid Player",
        native_options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc, &options, &files)))),
    )
}

/// Separates `--name=value` options for mpv from the files to open.
fn split_args(args: impl Iterator<Item = String>) -> (Vec<(String, String)>, Vec<String>) {
    let mut options = Vec::new();
    let mut files = Vec::new();
    let mut only_files = false;
    for arg in args {
        match arg.strip_prefix("--") {
            Some("") if !only_files => only_files = true,
            Some(option) if !only_files => {
                let (name, value) = option.split_once('=').unwrap_or((option, "yes"));
                options.push((name.to_owned(), value.to_owned()));
            }
            _ => files.push(arg),
        }
    }
    (options, files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_arguments() {
        let args = ["--hwdec=no", "a.mp4", "--mute", "--", "--b.mp4"].map(String::from);
        let (options, files) = split_args(args.into_iter());
        assert_eq!(
            options,
            [("hwdec", "no"), ("mute", "yes")].map(|(a, b)| (a.to_owned(), b.to_owned()))
        );
        assert_eq!(files, ["a.mp4", "--b.mp4"]);
    }
}
