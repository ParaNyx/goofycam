#![windows_subsystem = "windows"]

//! GoofyCam — Windows webcam control panel.
//!
//! DirectShow-based: IAMCameraControl (Pan/Tilt/Roll/Zoom/Exposure/Iris/
//! Focus), IAMVideoProcAmp image controls, IAMStreamConfig formats,
//! hardware Zoom with a digital-crop fallback, live preview via a
//! SampleGrabber tap, plus a few lightweight pixel effects on preview
//! frames.
//!
//! Run with `--probe` for a read-only enumeration dump (no graph started).

mod comx;
mod directshow;
mod grabber;
mod models;
mod settings;
mod ui;
mod update;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version") {
        println!("GoofyCam {}", update::VERSION);
        return;
    }
    if args.iter().any(|a| a == "--probe") {
        std::process::exit(directshow::probe());
    }
    if args.iter().any(|a| a == "--graphtest") {
        std::process::exit(directshow::graphtest());
    }
    // Optional one-shot grab test against a named device index:
    // `--grabtest <index>` is handled by directshow::graphtest_index.
    if let Some(pos) = args.iter().position(|a| a == "--grabtest") {
        let idx: usize = args
            .get(pos + 1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        std::process::exit(directshow::graphtest_index(idx));
    }
    ui::run();
}
