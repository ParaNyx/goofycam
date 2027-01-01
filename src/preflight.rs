//! Startup dependency preflight.
//!
//! The EXE itself needs only inbox Windows DLLs (static CRT, verified via
//! dumpbin), but a clean/debloated PC can still be missing pieces GoofyCam
//! needs at *runtime*: DirectShow (quartz.dll), the SampleGrabber (qedit.dll),
//! a new-enough Windows build, and curl.exe (used by the updater; ships with
//! Windows 10 1903+). This runs before UI creation, logs every result to
//! crash.log, and — when something essential is missing — offers a one-click
//! repair download (Microsoft's official installers) instead of dying with
//! a useless error (or worse, silently).

use std::ffi::c_void;
use std::process::Command;

#[derive(Debug, Clone)]
pub(crate) struct DepReport {
    /// "10.0.19045" style, or "unknown".
    pub(crate) windows_build: String,
    pub(crate) windows_ok: bool,
    pub(crate) missing: Vec<&'static str>,
    pub(crate) curl_present: bool,
}

#[repr(C)]
struct OsVersionInfoW {
    dw_os_version_info_size: u32,
    dw_major_version: u32,
    dw_minor_version: u32,
    dw_build_number: u32,
    dw_platform_id: u32,
    sz_csd_version: [u16; 128],
}

#[link(name = "ntdll")]
extern "system" {
    fn RtlGetVersion(v: *mut OsVersionInfoW) -> i32;
}

fn os_build() -> (String, bool) {
    unsafe {
        let mut v = OsVersionInfoW {
            dw_os_version_info_size: std::mem::size_of::<OsVersionInfoW>() as u32,
            dw_major_version: 0,
            dw_minor_version: 0,
            dw_build_number: 0,
            dw_platform_id: 0,
            sz_csd_version: [0; 128],
        };
        let st = RtlGetVersion(&mut v);
        if st < 0 {
            return ("unknown".into(), true); // don't block on a failed probe
        }
        let build = v.dw_build_number;
        let label = format!(
            "{}.{}.{}",
            v.dw_major_version, v.dw_minor_version, build
        );
        // Windows 10 1903 (build 18362) is the floor: curl.exe ships there,
        // and SetProcessDpiAwarenessContext(-4)/modern theming assume it.
        (label, build >= 18362)
    }
}

fn dll_loads(name: &str) -> bool {
    // LoadLibrary (not LoadLibraryEx with flags) — these are plain system
    // DLLs; a NULL result means "not present / not loadable here".
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        match windows::Win32::System::LibraryLoader::LoadLibraryW(
            windows::core::PCWSTR(wide.as_ptr()),
        ) {
            Ok(_h) => {
                // Intentionally leak the probe handle: one-time startup
                // check, process-lifetime reference is harmless, and it
                // avoids depending on FreeLibrary feature gating.
                true
            }
            Err(_) => false,
        }
    }
}

fn curl_present() -> bool {
    // `where curl.exe` without a shell; success = found on PATH.
    Command::new("where.exe")
        .arg("curl.exe")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub(crate) fn check_dependencies() -> DepReport {
    let (build, windows_ok) = os_build();
    let mut missing: Vec<&'static str> = Vec::new();
    // quartz.dll = DirectShow core (graph + device enum). qedit.dll =
    // SampleGrabber/NullRenderer CLSIDs. comctl32 = common controls.
    // All inbox on any intact Windows 10/11; missing only on debloated/hostile images.
    if !dll_loads("quartz.dll") {
        missing.push("quartz.dll (DirectShow core)");
    }
    if !dll_loads("qedit.dll") {
        missing.push("qedit.dll (preview components)");
    }
    if !dll_loads("comctl32.dll") {
        missing.push("comctl32.dll (UI controls)");
    }
    let curl = curl_present();
    crate::log_crash(&format!(
        "preflight: windows={build} ok={windows_ok} missing=[{}] curl={curl}",
        if missing.is_empty() {
            "none".to_string()
        } else {
            missing.join(", ")
        }
    ));
    DepReport {
        windows_build: build,
        windows_ok,
        missing,
        curl_present: curl,
    }
}

/// Show the preflight dialog if anything essential is missing. Returns true
/// when the app should continue (everything present, or user chose to
/// continue anyway); false when the user opts to repair first (app exits;
/// the repair installer below opens).
pub(crate) fn prompt_if_missing(report: &DepReport) -> bool {
    if report.windows_ok && report.missing.is_empty() {
        return true; // curl optional (updater only) — never block startup on it
    }
    let mut problems: Vec<String> = Vec::new();
    if !report.windows_ok {
        problems.push(format!(
            "Windows build {} is too old. GoofyCam needs Windows 10 version 1903 (build 18362) or newer.",
            report.windows_build
        ));
    }
    if !report.missing.is_empty() {
        problems.push(format!(
            "Missing Windows components:\n• {}",
            report.missing.join("\n• ")
        ));
    }
    let body = format!(
        "GoofyCam can't start everything it needs on this PC:\n\n{}\n\nOpen Microsoft's repair downloads?",
        problems.join("\n\n")
    );
    let text: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
    let cap: Vec<u16> = "GoofyCam — missing components"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let r = unsafe {
        windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
            None,
            windows::core::PCWSTR(text.as_ptr()),
            windows::core::PCWSTR(cap.as_ptr()),
            windows::Win32::UI::WindowsAndMessaging::MB_YESNOCANCEL
                | windows::Win32::UI::WindowsAndMessaging::MB_ICONWARNING,
        )
    };
    use windows::Win32::UI::WindowsAndMessaging::{IDCANCEL, IDNO, IDYES};
    match r {
        IDYES => {
            open_repair_downloads();
            false
        }
        IDNO => true, // continue anyway (preview may fail with a clear status)
        _ => false,   // cancel/close = exit
    }
}

fn open_repair_downloads() {
    // Official Microsoft endpoints only:
    // - Windows 10/11 update (media creation / Windows Update is the repair
    //   for missing inbox DLLs; the VC++ redist is the usual missing piece).
    let urls = [
        "https://aka.ms/vs/17/release/vc_redist.x64.exe",
        "https://www.microsoft.com/software-download/windows10",
    ];
    for u in urls {
        let _ = Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", u])
            .spawn();
    }
    crate::log_crash("preflight: opened Microsoft repair downloads on user request");
}

// Keep c_void import referenced (LoadLibraryW generics use PCWSTR; the
// explicit cast keeps this module honest if the crate surface shifts).
#[allow(dead_code)]
fn _unused(_: *const c_void) {}
