//! ISampleGrabberCB callback object for the software-effects preview path.
//!
//! The `windows` crate has no DirectShow SampleGrabber types (only Media
//! Foundation grabbers), and qedit.h is not installed in this SDK, so the
//! grabber is driven through raw vtable slots in `directshow.rs`. The GUIDs
//! below were extracted from the SDK's strmiids.lib by parsing its COFF
//! symbol table (validated against four known GUIDs) and cross-checked
//! against qedit.dll bytes and the registry:
//!   CLSID_SampleGrabber  C1F400A0-3F08-11D3-9F0B-006008039E37
//!   CLSID_NullRenderer   C1F400A4-3F08-11D3-9F0B-006008039E37
//!   IID_ISampleGrabber   6B652FFF-11FE-4FCE-92AD-0266B5D7C78F
//!   IID_ISampleGrabberCB 0579154A-2B53-4994-B0D0-E773148EFF85
//!
//! This object implements ISampleGrabberCB (IUnknown + SampleCB + BufferCB)
//! with a hand-built vtable. BufferCB copies each RGB24 frame into shared
//! state (flipping to top-down RGB when the negotiated format is bottom-up);
//! the UI applies pixel effects and draws with GDI.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows::core::{GUID, HRESULT};

use crate::directshow::Frame;

pub(crate) const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_C000_000000000046);
pub(crate) const IID_ISAMPLEGRABBERCB: GUID =
    GUID::from_u128(0x0579154A_2B53_4994_B0D0_E773148EFF85);

const S_OK: HRESULT = HRESULT(0);
const E_NOINTERFACE: HRESULT = HRESULT(0x80004002u32 as i32);
const E_POINTER: HRESULT = HRESULT(0x80004003u32 as i32);

/// Shared state between the grabber callback (streaming thread) and the UI.
pub(crate) struct GrabberState {
    pub frames: Arc<Mutex<Option<Frame>>>,
    pub width: AtomicI32,
    pub height: AtomicI32,
    /// true when the negotiated format is already top-down (negative biHeight)
    pub top_down: AtomicBool,
    pub frames_received: AtomicU64,
    /// Frames dropped because the delivered length didn't match the
    /// negotiated RGB24 size (wrong negotiated format — see directshow.rs
    /// strategy ordering). Logged once so "no preview" is never silent.
    pub frames_dropped: AtomicU64,
}

impl GrabberState {
    pub(crate) fn new(width: i32, height: i32, top_down: bool) -> Self {
        GrabberState {
            frames: Arc::new(Mutex::new(None)),
            width: AtomicI32::new(width),
            height: AtomicI32::new(height),
            top_down: AtomicBool::new(top_down),
            frames_received: AtomicU64::new(0),
            frames_dropped: AtomicU64::new(0),
        }
    }
}

#[repr(C)]
struct GrabberCB {
    vtbl: *const GrabberCBVtbl,
    refcount: AtomicU32,
    state: Arc<GrabberState>,
}

#[repr(C)]
struct GrabberCBVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    sample_cb: unsafe extern "system" fn(*mut c_void, f64, *mut c_void) -> HRESULT,
    buffer_cb: unsafe extern "system" fn(*mut c_void, f64, *mut u8, i32) -> HRESULT,
}

static GRABBER_CB_VTBL: GrabberCBVtbl = GrabberCBVtbl {
    query_interface: qi_impl,
    add_ref: addref_impl,
    release: release_impl,
    sample_cb: sample_cb_impl,
    buffer_cb: buffer_cb_impl,
};

/// Create the callback object (refcount 1, owned by caller). The grabber
/// AddRefs it in SetCallback; the owner Releases once at teardown.
pub(crate) fn create_callback(state: Arc<GrabberState>) -> *mut c_void {
    let obj = Box::new(GrabberCB {
        vtbl: &GRABBER_CB_VTBL,
        refcount: AtomicU32::new(1),
        state,
    });
    Box::into_raw(obj) as *mut c_void
}

unsafe extern "system" fn qi_impl(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if this.is_null() || iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let obj = &*(this as *const GrabberCB);
    let want = &*iid;
    if *want == IID_IUNKNOWN || *want == IID_ISAMPLEGRABBERCB {
        obj.refcount.fetch_add(1, Ordering::SeqCst);
        *out = this;
        S_OK
    } else {
        *out = std::ptr::null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn addref_impl(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    let obj = &*(this as *const GrabberCB);
    obj.refcount.fetch_add(1, Ordering::SeqCst) + 1
}

unsafe extern "system" fn release_impl(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    let obj = &*(this as *const GrabberCB);
    let prev = obj.refcount.fetch_sub(1, Ordering::SeqCst);
    if prev == 1 {
        // Last reference: destroy the object (drops the Arc<GrabberState>).
        drop(Box::from_raw(this as *mut GrabberCB));
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn sample_cb_impl(
    _this: *mut c_void,
    _sample_time: f64,
    _sample: *mut c_void,
) -> HRESULT {
    // We registered for BufferCB (WhichMethodToCallback = 1); be permissive.
    S_OK
}

unsafe extern "system" fn buffer_cb_impl(
    this: *mut c_void,
    _sample_time: f64,
    buf: *mut u8,
    len: i32,
) -> HRESULT {
    if this.is_null() || buf.is_null() || len <= 0 {
        return S_OK;
    }
    let obj = &*(this as *const GrabberCB);
    let w = obj.state.width.load(Ordering::Relaxed);
    let h = obj.state.height.load(Ordering::Relaxed);
    if w <= 0 || h <= 0 {
        return S_OK;
    }
    let wu = w as usize;
    let hu = h as usize;
    let stride = (wu * 3 + 3) & !3;
    let need = stride * hu;
    if (len as usize) < need {
        // Wrong negotiated format (e.g. MJPG pass-through): count + log
        // the first occurrence so this failure mode is never silent again.
        let dropped = obj.state.frames_dropped.fetch_add(1, Ordering::Relaxed) + 1;
        if dropped == 1 {
            crate::log_crash(&format!(
                "grabber: dropping frames with unexpected length (got {len}, expected >= {need} for {w}x{h} RGB24) — negotiated format is likely not RGB24"
            ));
        }
        return S_OK;
    }
    // Only read within the delivered buffer length (a driver negotiating a
    // different format than expected must never cause an out-of-bounds read).
    let avail = (len as usize).min(need);
    let src = std::slice::from_raw_parts(buf, avail);
    let top_down = obj.state.top_down.load(Ordering::Relaxed);
    let mut rgb = vec![0u8; wu * hu * 3];
    for y in 0..hu {
        // Grabber RGB24 buffers are usually bottom-up (positive biHeight):
        // buffer row 0 is the last image row. Top-down formats skip the flip.
        let src_row = if top_down { y } else { hu - 1 - y };
        let Some(srow) = src.get(src_row * stride..src_row * stride + wu * 3) else {
            continue;
        };
        let drow = &mut rgb[y * wu * 3..(y + 1) * wu * 3];
        for (dst, s) in drow.chunks_exact_mut(3).zip(srow.chunks_exact(3)) {
            dst[0] = s[2]; // R
            dst[1] = s[1]; // G
            dst[2] = s[0]; // B
        }
    }
    if let Ok(mut slot) = obj.state.frames.lock() {
        *slot = Some(Frame {
            width: w,
            height: h,
            rgb,
        });
    }
    let received = obj.state.frames_received.fetch_add(1, Ordering::Relaxed) + 1;
    if received == 1 {
        crate::log_crash(&format!(
            "grabber: first frame received ({w}x{h}, len={len})"
        ));
    }
    S_OK
}
