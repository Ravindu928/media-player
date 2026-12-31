// Do not open a console window next to the player on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod engine;
mod fonts;
mod icons;
mod player;
mod video;

use eframe::egui;

const HELP: &str = "Usage: vidplayer [file, folder or URL ...]";

fn main() -> eframe::Result {
    let files: Vec<String> = std::env::args().skip(1).collect();
    if files.iter().any(|f| f == "--help" || f == "-h") {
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
        Box::new(|cc| Ok(Box::new(app::App::new(cc, &files)))),
    )
}
