//! Small COM vtable helpers.
//!
//! The `windows` crate re-exports most DirectShow interfaces, but a handful
//! of smaller interfaces we need (IAMCameraControl, IAMVideoProcAmp,
//! IAMStreamConfig, IVMRWindowlessControl9, IVMRFilterConfig9, ICreateDevEnum,
//! IEnumMoniker) are not exposed there. We call those through raw vtable
//! pointers using the IIDs verified against the Windows SDK headers on this
//! machine (strmif.h, vmr9.h, objidl.h, oaidl.h, uuids.h). Slot indices below
//! are documented with their header line numbers where they were confirmed.
//!
//! Calls go through *typed* function-pointer signatures per arity.
//!
//! Root-cause note (found via staged probe diagnostics): the vtable entry
//! must be read as a pointer-sized `usize`. Reading it as `c_void` (via
//! `*const c_void` deref / `ptr::read`) copies only `size_of::<c_void>()`
//! bytes, so the subsequent transmute reads stack garbage past the variable
//! and calls a wild address (0xC0000005). Indexing via `*const usize` fixes
//! both the read size and the slot scaling (slot * 8 bytes).

use std::ffi::c_void;
use windows::core::{GUID, HRESULT};

macro_rules! call_slot {
    ($ptr:expr, $slot:expr, $f:ty) => {{
        let vtbl = *($ptr as *const *const c_void);
        let entry: usize = *(vtbl.cast::<usize>().add($slot));
        let f: $f = std::mem::transmute_copy(&entry);
        f
    }};
}

/// Call method `slot` with 0 arguments.
pub(crate) unsafe fn call0(ptr: *mut c_void, slot: usize) -> HRESULT {
    if ptr.is_null() {
        return HRESULT(0x80004003u32 as i32); // E_POINTER
    }
    type F = unsafe extern "system" fn(*mut c_void) -> HRESULT;
    call_slot!(ptr, slot, F)(ptr)
}

/// Call method `slot` with 1 argument word.
pub(crate) unsafe fn call1(ptr: *mut c_void, slot: usize, a1: usize) -> HRESULT {
    if ptr.is_null() {
        return HRESULT(0x80004003u32 as i32);
    }
    type F = unsafe extern "system" fn(*mut c_void, usize) -> HRESULT;
    call_slot!(ptr, slot, F)(ptr, a1)
}

/// Call method `slot` with 2 argument words.
pub(crate) unsafe fn call2(ptr: *mut c_void, slot: usize, a1: usize, a2: usize) -> HRESULT {
    if ptr.is_null() {
        return HRESULT(0x80004003u32 as i32);
    }
    type F = unsafe extern "system" fn(*mut c_void, usize, usize) -> HRESULT;
    call_slot!(ptr, slot, F)(ptr, a1, a2)
}

/// Call method `slot` with 3 argument words.
pub(crate) unsafe fn call3(ptr: *mut c_void, slot: usize, a1: usize, a2: usize, a3: usize) -> HRESULT {
    if ptr.is_null() {
        return HRESULT(0x80004003u32 as i32);
    }
    type F = unsafe extern "system" fn(*mut c_void, usize, usize, usize) -> HRESULT;
    call_slot!(ptr, slot, F)(ptr, a1, a2, a3)
}

/// Call method `slot` with 4 argument words.
pub(crate) unsafe fn call4(
    ptr: *mut c_void,
    slot: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
) -> HRESULT {
    if ptr.is_null() {
        return HRESULT(0x80004003u32 as i32);
    }
    type F = unsafe extern "system" fn(*mut c_void, usize, usize, usize, usize) -> HRESULT;
    call_slot!(ptr, slot, F)(ptr, a1, a2, a3, a4)
}

/// Call method `slot` with 6 argument words (IAMCameraControl::GetRange).
pub(crate) unsafe fn call6(
    ptr: *mut c_void,
    slot: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
) -> HRESULT {
    if ptr.is_null() {
        return HRESULT(0x80004003u32 as i32);
    }
    type F = unsafe extern "system" fn(*mut c_void, usize, usize, usize, usize, usize, usize) -> HRESULT;
    call_slot!(ptr, slot, F)(ptr, a1, a2, a3, a4, a5, a6)
}

/// QueryInterface for `iid` on the interface behind `ptr`. Returns the new
/// pointer (with an added reference) on success.
pub(crate) unsafe fn qi(ptr: *mut c_void, iid: &GUID) -> Option<*mut c_void> {
    if ptr.is_null() {
        return None;
    }
    let mut out: *mut c_void = std::ptr::null_mut();
    let hr = call2(ptr, 0, iid as *const GUID as usize, &mut out as *mut _ as usize);
    if hr.is_ok() && !out.is_null() {
        Some(out)
    } else {
        None
    }
}

/// Release a COM pointer if non-null.
pub(crate) unsafe fn release(ptr: *mut c_void) {
    if !ptr.is_null() {
        let _ = call0(ptr, 2);
    }
}
