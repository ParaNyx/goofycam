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

use std::ffi::c_void;

mod comx;
mod directshow;
mod grabber;
mod models;
mod preflight;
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

/// Vectored exception handler: logs native faults (access violations inside
/// camera-driver COM code) to crash.log before the process dies. Rust panic
/// hooks cannot see these — an AV in a driver DLL unwinds straight past us —
/// and in a GUI-subsystem app the result is a silent disappearance, which is
/// exactly the "window appears, then crashes, can't interact" report shape.
/// Returns EXCEPTION_CONTINUE_SEARCH so normal Windows error handling (and
/// the fatal dialog path) is unaffected. Foreign exceptions (other DLLs'
/// SEH, .NET interop, debugger-injected) are not first-chance here unless
/// they are fatal access violations — we log those code ranges only.
// Minimal EXCEPTION_POINTERS/RECORD layouts (winnt.h). Declared locally
// instead of via crate features so no extra feature flags are needed.
#[repr(C)]
struct ExceptionRecord {
    exception_code: u32,
    exception_flags: u32,
    exception_record: *mut ExceptionRecord,
    exception_address: *mut c_void,
    number_parameters: u32,
    _pad: u32,
    exception_information: [usize; 15],
}

#[repr(C)]
struct ExceptionPointers {
    exception_record: *mut ExceptionRecord,
    context_record: *mut c_void,
}

type VehHandler = unsafe extern "system" fn(*mut ExceptionPointers) -> i32;

#[link(name = "kernel32")]
extern "system" {
    fn AddVectoredExceptionHandler(first: u32, handler: Option<VehHandler>) -> *mut c_void;
}

unsafe extern "system" fn veh_log(info: *mut ExceptionPointers) -> i32 {
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
    if info.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let rec = (*info).exception_record;
    if rec.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let code = (*rec).exception_code;
    // 0xC0000005 = ACCESS_VIOLATION, 0xC000001D = ILLEGAL_INSTRUCTION,
    // 0xC0000096 = PRIV_INSTRUCTION.
    let interesting = matches!(code, 0xC0000005 | 0xC000001D | 0xC0000096);
    if interesting {
        log_crash(&format!(
            "native fault 0x{code:08X} at {:p}",
            (*rec).exception_address
        ));
    }
    EXCEPTION_CONTINUE_SEARCH
}

fn install_veh() {
    unsafe {
        let _ = AddVectoredExceptionHandler(1, Some(veh_log));
    }
}

fn main() {
    install_veh();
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
    // Dependency preflight (before any UI): Windows build + inbox DLLs the
    // graph/UI need. A clean/debloated PC missing them used to die silently;
    // now it gets a clear dialog with Microsoft repair downloads.
    let report = preflight::check_dependencies();
    if !preflight::prompt_if_missing(&report) {
        return;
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
