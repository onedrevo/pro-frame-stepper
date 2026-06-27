#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod decoder;
mod app;

use app::FrameStepperApp;

fn main() -> eframe::Result {
    // Initialize logging for FFmpeg and application errors
    env_logger::init_from_env(
        env_logger::Env::new().default_filter_or("warn"),
    );

    // Initialize the FFmpeg library (registers all codecs, formats, demuxers)
    ffmpeg_next::init().expect("Failed to initialize FFmpeg library. \
        Ensure FFmpeg development libraries are installed on your system.");

    log::info!("FFmpeg initialized successfully");

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 960.0])
            .with_min_inner_size([800.0, 600.0])
            .with_title("Pro Frame Stepper"),
        ..Default::default()
    };

    eframe::run_native(
        "Pro Frame Stepper",
        options,
        Box::new(|_cc| Ok(Box::<FrameStepperApp>::default())),
    )
}
