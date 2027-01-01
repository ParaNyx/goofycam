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

/// Append a line to %LOCALAPPDATA%\GoofyCam\crash.log (best effort).
/// In a GUI-subsystem app a panic is otherwise invisible — this makes any
/// fault on a user's machine diagnosable after the fact.
pub(crate) fn log_crash(msg: &str) {
    let path = std::env::var("LOCALAPPDATA")
        .ok()
        .map(|d| std::path::PathBuf::from(d).join("GoofyCam").join("crash.log"));
    if let Some(p) = path {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
            let _ = writeln!(f, "[GoofyCam v{}] {}", update::VERSION, msg);
        }
    }
    eprintln!("[GoofyCam crash] {msg}");
}

fn main() {
    // Unexpected panics (only reachable on machines whose drivers expose
    // paths this dev box can't exercise) must not kill the app silently.
    std::panic::set_hook(Box::new(|info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".into());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic".into()
        };
        log_crash(&format!("panic at {loc}: {payload}"));
    }));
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
    // Last line of defence: an unexpected panic anywhere in the UI thread
    // becomes a friendly dialog (and a crash.log entry) instead of a silent
    // exit — critical for machines whose drivers hit paths we can't test.
    match std::panic::catch_unwind(|| ui::run()) {
        Ok(()) => {}
        Err(_) => {
            log_crash("ui::run panicked (see hook entry above)");
            ui::show_fatal_dialog();
        }
    }
}
