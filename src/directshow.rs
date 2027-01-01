//! DirectShow engine: enumeration, property control, format probing and the
//! preview graph (source -> VMR9 windowless).
//!
//! Typed interfaces come from the `windows` crate. The smaller interfaces
//! it does not expose (IAMCameraControl, IAMVideoProcAmp, IAMStreamConfig,
//! IVMRWindowlessControl9, IVMRFilterConfig9, ICreateDevEnum,
//! IEnumMoniker, IPropertyBag) are called through raw vtable slots verified
//! against the Windows SDK headers on this machine (strmif.h, vmr9.h,
//! objidl.h, oaidl.h, uuids.h). All raw calls use the typed-arity helpers in
//! `comx` (call0..call6) — see there for why variadic calls are unsafe here.

use std::ffi::c_void;
use std::mem::transmute;
use windows::core::{Interface, GUID, HRESULT, IUnknown as CoreIUnknown};
use windows::Win32::Media::DirectShow::{
    IBaseFilter, IFilterGraph, IFilterGraph2, IMediaControl, IPin, PINDIR_INPUT, PINDIR_OUTPUT,
};
use windows::Win32::Media::MediaFoundation::{AM_MEDIA_TYPE, VIDEOINFOHEADER};
use windows::Win32::System::Com::{
    CoCreateInstance, CreateBindCtx, IBindCtx, CLSCTX_INPROC_SERVER,
};

use crate::comx;
use crate::models::{CamCtrl, Effect, PropertyInfo, PropId, VidCtrl, VideoFormat};

pub(crate) const S_OK: HRESULT = HRESULT(0);

// --- IIDs (verified in headers) --------------------------------------------
const IID_IAMCameraControl: GUID = GUID::from_u128(0xC6E13370_30AC_11D0_A18C_00A0C9118956);
const IID_IAMVideoProcAmp: GUID = GUID::from_u128(0xC6E13360_30AC_11D0_A18C_00A0C9118956);
const IID_IAMStreamConfig: GUID = GUID::from_u128(0xC6E13340_30AC_11D0_A18C_00A0C9118956);
const IID_ICreateDevEnum: GUID = GUID::from_u128(0x29840822_5B84_11D0_BD3B_00A0C911CE86);
const IID_IPropertyBag: GUID = GUID::from_u128(0x55272A00_42CB_11CE_8135_00AA004BB851);
const IID_IVMRWindowlessControl9: GUID = GUID::from_u128(0x8F537D09_F85E_4414_B23B_502E54C79927);
const IID_IVMRFilterConfig9: GUID = GUID::from_u128(0x5A804648_4F66_4867_9C43_4F5C822CF1B8);
const IID_IBaseFilter: GUID = GUID::from_u128(0x56A86895_0AD4_11CE_B03A_0020AF0BA770);

const CLSID_VMR9: GUID = GUID::from_u128(0x51B4ABF3_748F_4E3B_A276_C828330E926A);
const CLSID_SYSTEM_DEVICE_ENUM: GUID = GUID::from_u128(0x62BE5D10_60EB_11D0_BD3B_00A0C911CE86);
const CLSID_VIDEO_INPUT_CATEGORY: GUID = GUID::from_u128(0x860BB310_5D01_11D0_BD3B_00A0C911CE86);
const CLSID_FILTER_GRAPH: GUID = GUID::from_u128(0xE436EBB3_524F_11CE_9F53_0020AF0BA770);
const MEDIATYPE_VIDEO: GUID = GUID::from_u128(0x73646976_0000_0010_8000_00AA00389B71);
const FORMAT_VideoInfo: GUID = GUID::from_u128(0x05589F80_C356_11CE_BF01_00AA0055595A);
// FORMAT_VideoInfo2 = F72A76A0-EB0A-11D0-ACE4-0000C0CC16BA (shared\uuids.h).
// Layout (dvdmedia.h tagVIDEOINFOHEADER2 / ksmedia.h tagKS_VIDEOINFOHEADER2):
// rcSource(16) rcTarget(16) dwBitRate(4) dwBitErrorRate(4) AvgTimePerFrame(8)
// = 48, then dwInterlaceFlags/dwCopyProtectFlags/dwPictAspectRatioX/Y/
// dwControlFlags/dwReserved2 (6*4=24) => bmiHeader at offset 72, NOT 48.
// Treating VideoInfo2 as VideoInfo reads dwInterlaceFlags-as-biSize, width
// at offset 52 (= AvgTimePerFrame high? garbage) etc. and drops every mode.
const FORMAT_VideoInfo2: GUID = GUID::from_u128(0xF72A76A0_EB0A_11D0_ACE4_0000C0CC16BA);
const MEDIATYPE_STREAM: GUID = GUID::from_u128(0xE436EB83_524F_11CE_9F53_0020AF0BA770);
const MEDIASUBTYPE_RGB24: GUID = GUID::from_u128(0xE436EB7D_524F_11CE_9F53_0020AF0BA770);
const MEDIASUBTYPE_RGB32: GUID = GUID::from_u128(0xE436EB7E_524F_11CE_9F53_0020AF0BA770);

const VMR9_MODE_WINDOWLESS: u32 = 0x2;
const VMR9AR_LETTERBOX: u32 = 1;

// --- Device enumeration ----------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct DeviceEntry {
    pub(crate) friendly_name: String,
    pub(crate) display_name: String,
}

pub(crate) fn enumerate_devices() -> Vec<DeviceEntry> {
    let mut out = Vec::new();
    unsafe {
        let dev_enum: CoreIUnknown =
            match CoCreateInstance(&CLSID_SYSTEM_DEVICE_ENUM, None, CLSCTX_INPROC_SERVER) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("[camlens] SystemDeviceEnum CoCreate failed: {e}");
                    return out;
                }
            };
        let Some(create_dev) = comx::qi(dev_enum.as_raw(), &IID_ICreateDevEnum) else {
            eprintln!("[camlens] ICreateDevEnum QI failed");
            return out;
        };
        let mut enum_moniker: *mut c_void = std::ptr::null_mut();
        // ICreateDevEnum::CreateClassEnumerator = slot 3
        let hr = comx::call3(
            create_dev,
            3,
            &CLSID_VIDEO_INPUT_CATEGORY as *const GUID as usize,
            &mut enum_moniker as *mut _ as usize,
            0,
        );
        comx::release(create_dev);
        if hr.is_err() || enum_moniker.is_null() {
            eprintln!("[camlens] CreateClassEnumerator hr=0x{:08X} ptr={:p}", hr.0 as u32, enum_moniker);
            return out;
        }
        let mut fetched: u32 = 0;
        loop {
            let mut moniker: *mut c_void = std::ptr::null_mut();
            // IEnumMoniker::Next = slot 3
            let hr = comx::call3(
                enum_moniker,
                3,
                1,
                &mut moniker as *mut _ as usize,
                &mut fetched as *mut _ as usize,
            );
            if hr.is_err() || moniker.is_null() || fetched == 0 {
                if out.is_empty() {
                    eprintln!("[camlens] first Next hr=0x{:08X} fetched={} moniker={:p}", hr.0 as u32, fetched, moniker);
                }
                break;
            }
            let entry = read_moniker_info(moniker);
            comx::release(moniker);
            if let Some(e) = entry {
                out.push(e);
            }
        }
        comx::release(enum_moniker);
    }
    out
}

/// IMoniker::GetDisplayName = slot 20 (IBindCtx*, IMoniker*, LPOLESTR*).
/// Returns the full moniker path — the most stable per-device key available.
unsafe fn moniker_display_name(moniker: *mut c_void, bind_ctx: *mut c_void) -> Option<String> {
    let mut ole_str: *mut u16 = std::ptr::null_mut();
    let hr = comx::call3(
        moniker,
        20,
        bind_ctx as usize,
        0,
        &mut ole_str as *mut _ as usize,
    );
    if hr.is_err() || ole_str.is_null() {
        return None;
    }
    let mut len = 0usize;
    while *ole_str.add(len) != 0 {
        len += 1;
    }
    let s = String::from_utf16_lossy(std::slice::from_raw_parts(ole_str, len));
    windows::Win32::System::Com::CoTaskMemFree(Some(ole_str as *const c_void));
    Some(s)
}

unsafe fn read_moniker_info(moniker: *mut c_void) -> Option<DeviceEntry> {
    // IMoniker::BindToStorage = slot 9
    // (IUnknown 0-2, IPersist::GetClassID 3, IPersistStream 4-7,
    //  BindToObject 8, BindToStorage 9)
    let bind_ctx: IBindCtx = CreateBindCtx(0).ok()?;
    let display = moniker_display_name(moniker, bind_ctx.as_raw())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let mut storage: *mut c_void = std::ptr::null_mut();
    let hr = comx::call4(
        moniker,
        9,
        bind_ctx.as_raw() as usize,
        0,
        &IID_IPropertyBag as *const GUID as usize,
        &mut storage as *mut _ as usize,
    );
    if hr.is_err() || storage.is_null() {
        return None;
    }
    let friendly = property_bag_read_string(storage, "FriendlyName").unwrap_or_else(|| "Camera".into());
    let device_path = property_bag_read_string(storage, "DevicePath").unwrap_or_default();
    comx::release(storage);
    // Stable key: full moniker display name wins; else device path; else friendly name.
    let key = if !display.is_empty() {
        display
    } else if !device_path.is_empty() {
        device_path
    } else {
        friendly.clone()
    };
    Some(DeviceEntry {
        friendly_name: friendly,
        display_name: key,
    })
}

/// Read a string property from an IPropertyBag (Read = slot 3).
/// VARIANT on x64 is 24 bytes; VT_BSTR = 8, payload at offset 8.
unsafe fn property_bag_read_string(bag: *mut c_void, name: &str) -> Option<String> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut variant = [0u8; 24];
    variant[0..2].copy_from_slice(&8u16.to_le_bytes()); // VT_BSTR
    let hr = comx::call3(
        bag,
        3,
        wide.as_ptr() as usize,
        variant.as_mut_ptr() as usize,
        0,
    );
    if hr.is_err() {
        return None;
    }
    let bstr_ptr = u64::from_le_bytes(variant[8..16].try_into().ok()?) as *const u16;
    if bstr_ptr.is_null() {
        return None;
    }
    // BSTR prefix is the BYTE length; convert to UTF-16 char count.
    let byte_len = *(bstr_ptr as *const i32).sub(1);
    if byte_len < 0 {
        free_bstr(bstr_ptr);
        return None;
    }
    let chars_len = (byte_len as usize) / 2;
    let slice = std::slice::from_raw_parts(bstr_ptr, chars_len);
    let s = String::from_utf16_lossy(slice);
    free_bstr(bstr_ptr);
    Some(s)
}

unsafe fn free_bstr(ptr: *const u16) {
    #[link(name = "oleaut32")]
    extern "system" {
        fn SysFreeString(bstr: *mut u16);
    }
    SysFreeString(ptr as *mut u16);
}

// --- Binding a device ------------------------------------------------------

pub(crate) struct BoundDevice {
    pub(crate) filter: IBaseFilter,
    pub(crate) friendly_name: String,
    pub(crate) display_name: String,
    pub(crate) moniker_ptr: *mut c_void,
}

pub(crate) fn bind_device(index: usize) -> Result<BoundDevice, String> {
    unsafe {
        let dev_enum: CoreIUnknown =
            CoCreateInstance(&CLSID_SYSTEM_DEVICE_ENUM, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("SystemDeviceEnum: {e}"))?;
        let Some(create_dev) = comx::qi(dev_enum.as_raw(), &IID_ICreateDevEnum) else {
            return Err("ICreateDevEnum QI failed".into());
        };
        let mut enum_moniker: *mut c_void = std::ptr::null_mut();
        let hr = comx::call3(
            create_dev,
            3,
            &CLSID_VIDEO_INPUT_CATEGORY as *const GUID as usize,
            &mut enum_moniker as *mut _ as usize,
            0,
        );
        comx::release(create_dev);
        if hr.is_err() || enum_moniker.is_null() {
            return Err("CreateClassEnumerator failed".into());
        }
        let mut found: Option<*mut c_void> = None;
        for _ in 0..=index {
            let mut moniker: *mut c_void = std::ptr::null_mut();
            let mut fetched: u32 = 0;
            let hr = comx::call3(
                enum_moniker,
                3,
                1,
                &mut moniker as *mut _ as usize,
                &mut fetched as *mut _ as usize,
            );
            if hr.is_err() || moniker.is_null() || fetched == 0 {
                break;
            }
            if let Some(old) = found.replace(moniker) {
                comx::release(old);
            }
        }
        comx::release(enum_moniker);
        let moniker = found.ok_or_else(|| "device index out of range".to_string())?;

        // IMoniker::BindToObject = slot 8.
        let bind_ctx: IBindCtx = CreateBindCtx(0).map_err(|e| format!("CreateBindCtx: {e}"))?;
        let mut obj: *mut c_void = std::ptr::null_mut();
        let hr = comx::call4(
            moniker,
            8,
            bind_ctx.as_raw() as usize,
            0,
            &IID_IBaseFilter as *const GUID as usize,
            &mut obj as *mut _ as usize,
        );
        if hr.is_err() || obj.is_null() {
            comx::release(moniker);
            return Err(format!("BindToObject failed: 0x{:08X}", hr.0 as u32));
        }
        let filter: IBaseFilter = transmute::<*mut c_void, IBaseFilter>(obj);

        // Friendly name / stable key via property bag + moniker display name.
        let (friendly, display) = match CreateBindCtx(0) {
            Ok(ctx2) => {
                let disp = moniker_display_name(moniker, ctx2.as_raw())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_default();
                let mut storage: *mut c_void = std::ptr::null_mut();
                let _ = comx::call4(
                    moniker,
                    9,
                    ctx2.as_raw() as usize,
                    0,
                    &IID_IPropertyBag as *const GUID as usize,
                    &mut storage as *mut _ as usize,
                );
                if !storage.is_null() {
                    let f = property_bag_read_string(storage, "FriendlyName")
                        .unwrap_or_else(|| "Camera".into());
                    let d = property_bag_read_string(storage, "DevicePath").unwrap_or_default();
                    comx::release(storage);
                    let key = if !disp.is_empty() {
                        disp
                    } else if !d.is_empty() {
                        d
                    } else {
                        f.clone()
                    };
                    (f, key)
                } else {
                    ("Camera".into(), disp)
                }
            }
            Err(_) => ("Camera".into(), String::new()),
        };
        Ok(BoundDevice {
            filter,
            friendly_name: friendly,
            display_name: display,
            moniker_ptr: moniker,
        })
    }
}

impl BoundDevice {
    pub(crate) fn release_moniker(&mut self) {
        if !self.moniker_ptr.is_null() {
            unsafe { comx::release(self.moniker_ptr) };
            self.moniker_ptr = std::ptr::null_mut();
        }
    }
}

impl Drop for BoundDevice {
    fn drop(&mut self) {
        self.release_moniker();
    }
}

// --- Property control (IAMCameraControl / IAMVideoProcAmp) -----------------

struct PropIface {
    ptr: *mut c_void,
}

impl PropIface {
    unsafe fn get_range(&self, index: i32) -> Option<(i32, i32, i32, i32, i32)> {
        let (mut mn, mut mx, mut step, mut def, mut caps) = (0i32, 0i32, 0i32, 0i32, 0i32);
        // GetRange = slot 3: (prop, *min, *max, *step, *default, *caps)
        let hr = comx::call6(
            self.ptr,
            3,
            index as usize,
            &mut mn as *mut _ as usize,
            &mut mx as *mut _ as usize,
            &mut step as *mut _ as usize,
            &mut def as *mut _ as usize,
            &mut caps as *mut _ as usize,
        );
        if hr.is_ok() {
            Some((mn, mx, step, def, caps))
        } else {
            None
        }
    }

    unsafe fn get(&self, index: i32) -> Option<(i32, i32)> {
        let (mut v, mut f) = (0i32, 0i32);
        // Get = slot 5: (prop, *value, *flags)
        let hr = comx::call3(
            self.ptr,
            5,
            index as usize,
            &mut v as *mut _ as usize,
            &mut f as *mut _ as usize,
        );
        if hr.is_ok() {
            Some((v, f))
        } else {
            None
        }
    }

    unsafe fn set(&self, index: i32, value: i32, flags: i32) -> HRESULT {
        // Set = slot 4: (prop, value, flags)
        comx::call3(self.ptr, 4, index as usize, value as usize, flags as usize)
    }
}

impl Drop for PropIface {
    fn drop(&mut self) {
        unsafe { comx::release(self.ptr) };
    }
}

fn query_prop_iface(filter: &IBaseFilter, camera: bool) -> Option<PropIface> {
    let iid = if camera {
        &IID_IAMCameraControl
    } else {
        &IID_IAMVideoProcAmp
    };
    let ptr = unsafe { comx::qi(filter.as_raw(), iid) }?;
    Some(PropIface { ptr })
}

const CAM_PROPS: [CamCtrl; 7] = [
    CamCtrl::Pan,
    CamCtrl::Tilt,
    CamCtrl::Roll,
    CamCtrl::Zoom,
    CamCtrl::Exposure,
    CamCtrl::Iris,
    CamCtrl::Focus,
];
const VID_PROPS: [VidCtrl; 10] = [
    VidCtrl::Brightness,
    VidCtrl::Contrast,
    VidCtrl::Hue,
    VidCtrl::Saturation,
    VidCtrl::Sharpness,
    VidCtrl::Gamma,
    VidCtrl::ColorEnable,
    VidCtrl::WhiteBalance,
    VidCtrl::BacklightCompensation,
    VidCtrl::Gain,
];

/// Normalize a driver-reported range: some drivers return min > max,
/// step = 0, or a default/current outside [min, max] — all of which would
/// break slider math (and `i32::clamp` panics when min > max).
fn normalize_range(min: i32, max: i32, step: i32, default: i32, value: i32) -> (i32, i32, i32, i32, i32) {
    let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
    let step = if step <= 0 { 1 } else { step.min(hi.saturating_sub(lo).max(1)) };
    // A degenerate fixed-value range is valid (lo == hi); keep it rather
    // than inventing a span, but never hand the UI an impossible range.
    (lo, hi, step, default.clamp(lo, hi), value.clamp(lo, hi))
}

/// Read one property with panic isolation: a single misbehaving driver call
/// must not take down device loading (or the whole app) for the other 16.
fn read_one_property(iface: &PropIface, id: PropId, index: i32) -> Option<PropertyInfo> {
    let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let range = iface.get_range(index)?;
        // Some UVC drivers (notably Sunplus integrated cams) answer
        // GetRange for a property like Zoom but fail Get() with
        // E_NOTIMPL/E_FAIL. Requiring both used to silently DELETE the
        // Zoom row entirely ("his cam should have zoom" — it does). Fall
        // back to the range default as the current value and infer flags
        // from the caps bitmask.
        let (value, flags) = match iface.get(index) {
            Some((v, f)) => (v, f),
            None => (
                range.3,
                if range.4 & PropId::FLAG_AUTO != 0 && range.4 & PropId::FLAG_MANUAL != 0 {
                    PropId::FLAG_MANUAL
                } else {
                    range.4 & 0x3
                },
            ),
        };
        Some((range, value, flags))
    }));
    let ((mn, mx, step, def, caps), v, f) = read.ok()??;
    let (lo, hi, st, def2, val) = normalize_range(mn, mx, step, def, v);
    Some(PropertyInfo {
        id,
        min: lo,
        max: hi,
        step: st,
        default: def2,
        caps_flags: caps,
        value: val,
        flags: f,
    })
}

pub(crate) fn read_properties(filter: &IBaseFilter) -> Vec<PropertyInfo> {
    let mut out = Vec::new();
    unsafe {
        if let Some(iface) = query_prop_iface(filter, true) {
            for c in CAM_PROPS {
                if let Some(info) = read_one_property(&iface, PropId::Cam(c), c as i32) {
                    out.push(info);
                }
            }
        }
        if let Some(iface) = query_prop_iface(filter, false) {
            for v in VID_PROPS {
                if let Some(info) = read_one_property(&iface, PropId::Vid(v), v as i32) {
                    out.push(info);
                }
            }
        }
    }
    out
}

pub(crate) fn set_property(filter: &IBaseFilter, id: PropId, value: i32, auto: bool) -> bool {
    let (camera, index) = match id {
        PropId::Cam(c) => (true, c as i32),
        PropId::Vid(v) => (false, v as i32),
    };
    let Some(iface) = query_prop_iface(filter, camera) else {
        return false;
    };
    let flags = if auto {
        PropId::FLAG_AUTO
    } else {
        PropId::FLAG_MANUAL
    };
    unsafe { iface.set(index, value, flags) }.is_ok()
}

// --- Formats (IAMStreamConfig) ---------------------------------------------

pub(crate) fn read_formats(filter: &IBaseFilter) -> Vec<VideoFormat> {
    let mut out = read_streamconfig_formats(filter);
    if out.is_empty() {
        // No IAMStreamConfig (or it reported no caps — common on virtual
        // cameras): fall back to the capture pin's advertised media types.
        out = unsafe { read_pin_formats(filter) };
    }
    out
}

fn read_streamconfig_formats(filter: &IBaseFilter) -> Vec<VideoFormat> {
    let mut out = Vec::new();
    let Some(stream_cfg) = (unsafe { comx::qi(filter.as_raw(), &IID_IAMStreamConfig) }) else {
        return out;
    };
    unsafe {
        let (mut count, mut size) = (0i32, 0i32);
        // GetNumberOfCapabilities = slot 5
        let hr = comx::call2(
            stream_cfg,
            5,
            &mut count as *mut _ as usize,
            &mut size as *mut _ as usize,
        );
        if hr.is_err() || size <= 0 || count <= 0 {
            comx::release(stream_cfg);
            return out;
        }
        // Some drivers report absurd capability sizes/counts. Cap both
        // before allocating or looping: a legitimate VIDEO_STREAM_CONFIG_CAPS
        // is well under 1 KiB and a real camera exposes far fewer than 256
        // stream formats. Without this a hostile/buggy driver can force a
        // huge allocation (or an effectively endless loop) during startup.
        if size > 4096 || count > 256 {
            comx::release(stream_cfg);
            return out;
        }
        let cap_buf = vec![0u8; size as usize];
        let mut seen: Vec<(i32, i32, i64, u32)> = Vec::new();
        for i in 0..count {
            let mut mt: *mut AM_MEDIA_TYPE = std::ptr::null_mut();
            // GetStreamCaps = slot 6
            let hr = comx::call3(
                stream_cfg,
                6,
                i as usize,
                &mut mt as *mut _ as usize,
                cap_buf.as_ptr() as usize,
            );
            if hr.is_err() || mt.is_null() {
                continue;
            }
            let fmt = parse_media_format(&*mt, i as usize);
            free_media_type(mt);
            if let Some(f) = fmt {
                let key = (f.width, f.height, f.fps_x100, f.subtype_fourcc);
                if !seen.contains(&key) {
                    seen.push(key);
                    out.push(f);
                }
            }
        }
    }
    unsafe { comx::release(stream_cfg) };
    out
}

/// Fallback format enumeration via the capture pin's media types.
unsafe fn read_pin_formats(filter: &IBaseFilter) -> Vec<VideoFormat> {
    let mut out = Vec::new();
    if let Ok(pin) = find_output_pin(filter) {
        if let Ok(en) = pin.EnumMediaTypes() {
            let mut mts = [std::ptr::null_mut::<AM_MEDIA_TYPE>(); 1];
            let mut fetched = 0u32;
            let mut idx = 0usize;
            loop {
                let hr = en.Next(&mut mts, Some(&mut fetched));
                if hr.is_err() || fetched == 0 {
                    break;
                }
                let mt_ptr = mts[0];
                if mt_ptr.is_null() {
                    continue;
                }
                if let Some(f) = parse_media_format(&*mt_ptr, idx) {
                    if !out.iter().any(|e: &VideoFormat| {
                        e.width == f.width
                            && e.height == f.height
                            && e.fps_x100 == f.fps_x100
                            && e.subtype_fourcc == f.subtype_fourcc
                    }) {
                        out.push(f);
                    }
                    idx += 1;
                }
                free_media_type(mt_ptr);
            }
        }
    }
    out
}

/// Byte offset of BITMAPINFOHEADER inside the format block, and the minimum
/// plausible cbFormat. VideoInfo: 48 (88 total). VideoInfo2: 48 + 6*4 = 72
/// (112 total) per dvdmedia.h/ksmedia.h — see FORMAT_VideoInfo2 comment.
fn vih_layout(formattype: &GUID) -> Option<(usize, u32)> {
    if *formattype == FORMAT_VideoInfo {
        Some((48, 88))
    } else if *formattype == FORMAT_VideoInfo2 {
        Some((72, 112))
    } else {
        None
    }
}

/// Probe/graphtest diagnostic: QI IAMStreamConfig on the filter and call
/// GetNumberOfCapabilities (slot 5) + GetFormat (slot 4) so an empty pin
/// enumeration can be told apart from a broken stream-config path.
/// IAMStreamConfig slots (strmif.h IAMStreamConfigVtbl): IUnknown 0-2,
/// SetFormat 3, GetFormat 4, GetNumberOfCapabilities 5, GetStreamCaps 6 —
/// the code elsewhere already uses 5/6, so 4 here is GetFormat, NOT a new
/// numbering. (The earlier "slot 3/4" comments in set_format/read_* were
/// counted from SetFormat=3 consistently; GetFormat=4 verified.)
unsafe fn dump_streamconfig(filter: &IBaseFilter, tag: &str) {
    let Some(sc) = comx::qi(filter.as_raw(), &IID_IAMStreamConfig) else {
        eprintln!("[probe-dump] {} IAMStreamConfig QI: NOT SUPPORTED", tag);
        return;
    };
    let (mut count, mut size) = (0i32, 0i32);
    let hr = comx::call2(sc, 5, &mut count as *mut _ as usize, &mut size as *mut _ as usize);
    eprintln!("[probe-dump] {} IAMStreamConfig GetNumberOfCapabilities hr=0x{:08X} count={} size={}", tag, hr.0 as u32, count, size);
    // GetFormat (slot 4): current format; some virtual cams only expose the
    // current mode here while GetNumberOfCapabilities claims 0.
    let mut mt: *mut AM_MEDIA_TYPE = std::ptr::null_mut();
    let hr2 = comx::call1(sc, 4, &mut mt as *mut _ as usize);
    eprintln!("[probe-dump] {} IAMStreamConfig GetFormat hr=0x{:08X} mt={:p}", tag, hr2.0 as u32, mt);
    if hr2.is_ok() && !mt.is_null() {
        let m = &*mt;
        eprintln!("[probe-dump]   GetFormat type major={} sub={} fmt={} cb={} parsed={:?}",
            guid_label(&m.majortype), guid_label(&m.subtype), guid_label(&m.formattype), m.cbFormat,
            parse_media_format(m, 0).map(|f| format!("{}x{}@{}", f.width, f.height, f.fps_x100)));
        free_media_type(mt);
    }
    if hr.is_ok() && size > 0 && count > 0 {
        let cap_buf = vec![0u8; size as usize];
        for i in 0..count.min(12) {
            let mut mt2: *mut AM_MEDIA_TYPE = std::ptr::null_mut();
            let hr3 = comx::call3(sc, 6, i as usize, &mut mt2 as *mut _ as usize, cap_buf.as_ptr() as usize);
            if hr3.is_err() || mt2.is_null() {
                eprintln!("[probe-dump]   GetStreamCaps[{}] hr=0x{:08X} mt={:p}", i, hr3.0 as u32, mt2);
                continue;
            }
            let m = &*mt2;
            eprintln!("[probe-dump]   GetStreamCaps[{}] major={} sub={} fmt={} cb={} parsed={:?}",
                i, guid_label(&m.majortype), guid_label(&m.subtype), guid_label(&m.formattype), m.cbFormat,
                parse_media_format(m, i as usize).map(|f| format!("{}x{}@{} sub={:08X}", f.width, f.height, f.fps_x100, f.subtype_fourcc)));
            free_media_type(mt2);
        }
    }
    comx::release(sc);
}

/// Human-readable GUID for diagnostics: prints the fourcc when the GUID is
/// a FOURCC subtype (…0000-0010-8000-00AA00389B71), else canonical hex.
fn guid_label(g: &GUID) -> String {
    let fourcc_tail: [u8; 8] = [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71];
    // GUID.data4 is [u8;8]; data2/data3 little-endian in memory.
    let is_fourcc = g.data2 == 0x0000 && g.data3 == 0x0010 && g.data4 == fourcc_tail;
    if is_fourcc {
        let b = g.data1.to_le_bytes();
        let txt: String = b.iter().map(|&c| if (32..127).contains(&c) { c as char } else { '.' }).collect();
        format!("'{}'({:08X})", txt, g.data1)
    } else {
        format!(
            "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
            g.data1, g.data2, g.data3, g.data4[0], g.data4[1], g.data4[2],
            g.data4[3], g.data4[4], g.data4[5], g.data4[6], g.data4[7]
        )
    }
}

/// Probe-mode dump of every pin + media type of a bound filter (stderr).
/// Used to diagnose formats=0: shows QueryDirection, EnumMediaTypes result,
/// and majortype/subtype/formattype/cbFormat/lSampleSize per type.
unsafe fn dump_filter_pins(filter: &IBaseFilter, tag: &str) {
    eprintln!("[probe-dump] === {} ===", tag);
    let en = match filter.EnumPins() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("[probe-dump] EnumPins failed: {}", e);
            return;
        }
    };
    let mut pi = 0usize;
    loop {
        let mut slot: [Option<IPin>; 1] = [None];
        let mut fetched = 0u32;
        let hr = en.Next(&mut slot, Some(&mut fetched));
        if hr.is_err() || fetched == 0 {
            eprintln!("[probe-dump] EnumPins.Next end hr=0x{:08X} fetched={}", hr.0 as u32, fetched);
            break;
        }
        let Some(pin) = slot[0].take() else { continue };
        let dir_hr = pin.QueryDirection();
        let dir = dir_hr.clone().unwrap_or(PINDIR_INPUT);
        let dir_name = if dir == PINDIR_OUTPUT { "OUTPUT" } else { "INPUT" };
        // Category via IKsPropertySet-like raw QueryInterface is overkill;
        // ConnectedTo tells us if already connected.
        let conn = pin.ConnectedTo().map(|_| "connected").unwrap_or("unconnected");
        eprintln!(
            "[probe-dump] pin[{pi}] dir={} (hr={}) state={}",
            dir_name,
            dir_hr.map(|_| "ok".to_string()).unwrap_or_else(|e| format!("{e}")),
            conn
        );
        match pin.EnumMediaTypes() {
            Ok(mut emt) => {
                let mut mts = [std::ptr::null_mut::<AM_MEDIA_TYPE>(); 1];
                let mut mi = 0usize;
                loop {
                    let mut f2 = 0u32;
                    let hr2 = emt.Next(&mut mts, Some(&mut f2));
                    if hr2.is_err() || f2 == 0 {
                        eprintln!("[probe-dump]   EnumMediaTypes.Next end hr=0x{:08X} fetched={} after {} types", hr2.0 as u32, f2, mi);
                        break;
                    }
                    let mt_ptr = mts[0];
                    if mt_ptr.is_null() {
                        eprintln!("[probe-dump]   mt[{mi}] NULL");
                        mi += 1;
                        continue;
                    }
                    let m = &*mt_ptr;
                    let parsed = parse_media_format(m, mi);
                    // Raw dims at both candidate offsets for cross-check.
                    let dims = |off: usize| -> String {
                        if m.pbFormat.is_null() || (m.cbFormat as usize) < off + 12 {
                            "n/a".to_string()
                        } else {
                            let b = m.pbFormat.add(off);
                            format!(
                                "biSize={} w={} h={}",
                                *(b as *const i32),
                                *(b.add(4) as *const i32),
                                *(b.add(8) as *const i32)
                            )
                        }
                    };
                    eprintln!(
                        "[probe-dump]   mt[{mi}] major={} sub={} fmt={} cb={} fixed={} sample={} bFirst={} | @48:{} | @72:{} | parsed={:?}",
                        guid_label(&m.majortype),
                        guid_label(&m.subtype),
                        guid_label(&m.formattype),
                        m.cbFormat,
                        m.bFixedSizeSamples.0,
                        m.lSampleSize,
                        m.bTemporalCompression.0,
                        dims(48),
                        dims(72),
                        parsed.as_ref().map(|f| format!("{}x{}@{} sub={:08X}", f.width, f.height, f.fps_x100, f.subtype_fourcc))
                    );
                    free_media_type(mt_ptr);
                    mi += 1;
                }
            }
            Err(e) => {
                eprintln!("[probe-dump]   EnumMediaTypes failed: {e}");
            }
        }
        pi += 1;
    }
    eprintln!("[probe-dump] === end {} ({} pins) ===", tag, pi);
}

unsafe fn parse_media_format(mt: &AM_MEDIA_TYPE, index: usize) -> Option<VideoFormat> {
    if mt.majortype != MEDIATYPE_VIDEO && mt.majortype != MEDIATYPE_STREAM {
        return None;
    }
    let Some((bmi_off, min_cb)) = vih_layout(&mt.formattype) else {
        return None;
    };
    if mt.pbFormat.is_null() || mt.cbFormat < min_cb {
        return None;
    }
    // AvgTimePerFrame is at offset 40 in both layouts (same prefix).
    let avg = *(mt.pbFormat.add(40) as *const i64);
    // BITMAPINFOHEADER: biSize@0 biWidth@4 biHeight@8 ...
    let base = mt.pbFormat.add(bmi_off);
    let bi_size = *(base as *const i32);
    let bi_w = *(base.add(4) as *const i32);
    let bi_h = *(base.add(8) as *const i32);
    // Sanity: a real BMIH starts with 40. When it doesn't at the expected
    // offset, try the other layout (some drivers mislabel VideoInfo2 blocks
    // or vice versa) before giving up — guarded by plausible dimensions.
    let (bi_w, bi_h) = if bi_size == 40 && bi_w > 0 && bi_h != 0 {
        (bi_w, bi_h)
    } else {
        let alt = if bmi_off == 48 { 72usize } else { 48usize };
        if mt.cbFormat as usize >= alt + 40 {
            let ab = mt.pbFormat.add(alt);
            let a_size = *(ab as *const i32);
            let a_w = *(ab.add(4) as *const i32);
            let a_h = *(ab.add(8) as *const i32);
            if a_size == 40 && a_w > 0 && a_h != 0 && a_w.abs() < 20000 && a_h.abs() < 20000 {
                (a_w, a_h)
            } else {
                return None;
            }
        } else {
            return None;
        }
    };
    if bi_w <= 0 || bi_h == 0 {
        return None;
    }
    let fps_x100 = if avg > 0 {
        ((10_000_000f64 / avg as f64) * 100.0).round() as i64
    } else {
        0
    };
    Some(VideoFormat {
        width: bi_w,
        height: bi_h.abs(),
        fps_x100,
        subtype_fourcc: mt.subtype.data1,
        media_type_index: index,
    })
}

/// True when the format block claims a top-down DIB (negative biHeight).
unsafe fn format_is_top_down(mt: &AM_MEDIA_TYPE) -> bool {
    let Some((bmi_off, min_cb)) = vih_layout(&mt.formattype) else {
        return false;
    };
    if mt.pbFormat.is_null() || mt.cbFormat < min_cb {
        return false;
    }
    *(mt.pbFormat.add(bmi_off + 8) as *const i32) < 0
}

/// Deep-copy an AM_MEDIA_TYPE (format block copied into CoTaskMem so the
/// existing `free_media_type` matches).
///
/// HARDENED (crash on real hardware: deterministic AV in the post-connect
/// candidate cleanup): `cbFormat`/`pbFormat` and `pUnk` come from driver
/// memory and are NOT trusted here:
/// - the copy length is capped (a bloated cbFormat previously over-read the
///   driver's format block), and
/// - `pUnk` is always nulled in the clone instead of AddRef-cloning whatever
///   pointer the driver left in the struct (a garbage pUnk AVs in AddRef).
/// The graph does not need pUnk for our connects (it carries an optional
/// allocator/converter hint), and a null pUnk is always safe to pass/free.
unsafe fn clone_media_type(m: &AM_MEDIA_TYPE) -> Option<Box<AM_MEDIA_TYPE>> {
    const MAX_FORMAT_COPY: usize = 4096;
    let mut out = Box::new(AM_MEDIA_TYPE::default());
    out.majortype = m.majortype;
    out.subtype = m.subtype;
    out.formattype = m.formattype;
    out.bFixedSizeSamples = m.bFixedSizeSamples;
    out.bTemporalCompression = m.bTemporalCompression;
    out.lSampleSize = m.lSampleSize;
    out.cbFormat = m.cbFormat;
    // pUnk deliberately left null (see above) — never AddRef driver memory.
    if m.cbFormat > 0 && !m.pbFormat.is_null() {
        if m.cbFormat as usize > MAX_FORMAT_COPY {
            return None;
        }
        let mem = windows::Win32::System::Com::CoTaskMemAlloc(m.cbFormat as usize);
        if mem.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(m.pbFormat, mem as *mut u8, m.cbFormat as usize);
        out.pbFormat = mem as *mut u8;
    }
    Some(out)
}

/// Enumerate a pin's advertised media types as (parsed-format, owned type)
/// pairs nearest-first to (want_w, want_h). Types without a parseable
/// dimensions block are skipped. Caller frees each type with
/// `free_media_type` after use (the returned boxes' pbFormat is CoTaskMem).
unsafe fn enumerated_types(pin: &IPin) -> Vec<(VideoFormat, Box<AM_MEDIA_TYPE>)> {
    let mut out = Vec::new();
    let Ok(en) = pin.EnumMediaTypes() else { return out };
    let mut mts = [std::ptr::null_mut::<AM_MEDIA_TYPE>(); 1];
    let mut idx = 0usize;
    loop {
        let mut fetched = 0u32;
        let hr = en.Next(&mut mts, Some(&mut fetched));
        if hr.is_err() || fetched == 0 {
            break;
        }
        let mt_ptr = mts[0];
        if mt_ptr.is_null() {
            continue;
        }
        if let Some(f) = parse_media_format(&*mt_ptr, idx) {
            if let Some(copy) = clone_media_type(&*mt_ptr) {
                out.push((f, copy));
            }
        }
        free_media_type(mt_ptr);
        idx += 1;
    }
    out
}

/// Pick the capture output pin: the first OUTPUT pin (both virtual cams
/// here expose exactly one). Uses the take-based enumeration (see
/// enum_pins_taken) so no pin is cloned out of a live-com enumerator slot.
/// A future multi-pin device should prefer the pin whose EnumMediaTypes
/// yields video types; PIN_CATEGORY_CAPTURE probing via IKsPropertySet was
/// deliberately not guessed at (slot/GUID correctness unverified against
/// these drivers) — first-output matches every single-pin source.
unsafe fn find_capture_pin(filter: &IBaseFilter) -> Result<IPin, String> {
    for pin in enum_pins_taken(filter)? {
        if pin.QueryDirection() == Ok(PINDIR_OUTPUT) {
            return Ok(pin);
        }
    }
    Err("no output pin on capture source".into())
}

unsafe fn free_media_type_values(m: &mut AM_MEDIA_TYPE) {
    if !m.pbFormat.is_null() {
        windows::Win32::System::Com::CoTaskMemFree(Some(m.pbFormat as *const c_void));
        m.pbFormat = std::ptr::null_mut();
    }
    let mut taken = std::mem::replace(&mut m.pUnk, std::mem::ManuallyDrop::new(None));
    let inner: Option<CoreIUnknown> = taken.take();
    drop(inner);
}

pub(crate) unsafe fn free_media_type(mt: *mut AM_MEDIA_TYPE) {
    if mt.is_null() {
        return;
    }
    let m = &mut *mt;
    if !m.pbFormat.is_null() {
        windows::Win32::System::Com::CoTaskMemFree(Some(m.pbFormat as *const c_void));
        m.pbFormat = std::ptr::null_mut();
    }
    {
        // pUnk is ManuallyDrop<Option<IUnknown>>: take the inner value out
        // and drop it (this Releases the COM reference).
        let mut taken = std::mem::replace(&mut m.pUnk, std::mem::ManuallyDrop::new(None));
        let inner: Option<CoreIUnknown> = taken.take();
        drop(inner);
    }
    windows::Win32::System::Com::CoTaskMemFree(Some(mt as *const c_void));
}

/// Apply a chosen format via IAMStreamConfig::SetFormat (slot 3).
/// Must be called while the graph is stopped.
pub(crate) fn set_format(filter: &IBaseFilter, fmt: &VideoFormat) -> bool {
    let stream_cfg = match unsafe { comx::qi(filter.as_raw(), &IID_IAMStreamConfig) } {
        Some(p) => p,
        None => return false,
    };
    unsafe {
        let (mut count, mut size) = (0i32, 0i32);
        let hr = comx::call2(
            stream_cfg,
            5,
            &mut count as *mut _ as usize,
            &mut size as *mut _ as usize,
        );
        if hr.is_err() || size <= 0 || size > 4096 || count <= 0 || count > 256 {
            comx::release(stream_cfg);
            return false;
        }
        let cap_buf = vec![0u8; size as usize];
        // Match in widening passes. The old exact (w,h,fps,subtype) match
        // silently failed whenever the driver rounded the frame interval
        // (e.g. advertises 29.97 as fps_x100=2997 while the saved label
        // says 3000) — set_format returned false, the driver kept its
        // 640x480 default, and the UI reported "requested 1080p, negotiated
        // 640x480" forever.
        let mut chosen: *mut AM_MEDIA_TYPE = std::ptr::null_mut();
        let mut fallback: Option<(*mut AM_MEDIA_TYPE, i64)> = None;
        for pass in 0..3u8 {
            for i in 0..count {
                let mut mt: *mut AM_MEDIA_TYPE = std::ptr::null_mut();
                let hr = comx::call3(
                    stream_cfg,
                    6,
                    i as usize,
                    &mut mt as *mut _ as usize,
                    cap_buf.as_ptr() as usize,
                );
                if hr.is_err() || mt.is_null() {
                    continue;
                }
                let parsed = parse_media_format(&*mt, i as usize);
                let Some(p) = parsed else {
                    free_media_type(mt);
                    continue;
                };
                if p.width != fmt.width || p.height != fmt.height {
                    free_media_type(mt);
                    continue;
                }
                let exact = p.fps_x100 == fmt.fps_x100 && p.subtype_fourcc == fmt.subtype_fourcc;
                let size_subtype = p.subtype_fourcc == fmt.subtype_fourcc;
                let hit = match pass {
                    0 => exact,
                    1 => size_subtype,
                    _ => true, // any fps/subtype at this size
                };
                if hit {
                    // Keep the first hit of this pass, but among same-size
                    // candidates prefer the closest fps (pass 2 fallback).
                    if pass < 2 {
                        chosen = mt;
                    } else {
                        let score = (p.fps_x100 - fmt.fps_x100).abs();
                        match &fallback {
                            None => fallback = Some((mt, score)),
                            Some((_, best)) if score < *best => {
                                // old candidate freed below via replacement
                                if let Some((old, _)) = fallback.take() {
                                    free_media_type(old);
                                }
                                fallback = Some((mt, score));
                            }
                            _ => free_media_type(mt),
                        }
                    }
                    if pass < 2 {
                        break;
                    }
                } else {
                    free_media_type(mt);
                }
            }
            if !chosen.is_null() {
                crate::log_crash(&format!(
                    "set_format: pass {} matched {}x{} for {}",
                    pass, fmt.width, fmt.height, fmt.label()
                ));
                break;
            }
        }
        if chosen.is_null() {
            if let Some((mt, _)) = fallback.take() {
                chosen = mt;
                crate::log_crash(&format!(
                    "set_format: fallback (any fps) matched {}x{} for {}",
                    fmt.width, fmt.height, fmt.label()
                ));
            }
        }
        if chosen.is_null() {
            comx::release(stream_cfg);
            return false;
        }
        // SetFormat (slot 3) takes a non-const AM_MEDIA_TYPE*.
        let hr = comx::call1(stream_cfg, 3, chosen as usize);
        free_media_type(chosen);
        comx::release(stream_cfg);
        hr.is_ok()
    }
}

// --- Graph -----------------------------------------------------------------
//
// Preview path: capture source -> ISampleGrabber (forces RGB24) ->
// Null Renderer. Frames arrive in `grabber::GrabberState`; the UI applies
// pixel effects + digital-zoom crop and draws them with GDI. This keeps one
// uniform preview path for every camera (including MJPG/YUY2-only ones,
// which the grabber's internal converter handles).

pub(crate) const CLSID_SAMPLEGRABBER: GUID =
    GUID::from_u128(0xC1F400A0_3F08_11D3_9F0B_006008039E37);
pub(crate) const CLSID_NULLRENDERER: GUID =
    GUID::from_u128(0xC1F400A4_3F08_11D3_9F0B_006008039E37);
pub(crate) const IID_ISAMPLEGRABBER: GUID =
    GUID::from_u128(0x6B652FFF_11FE_4FCE_92AD_0266B5D7C78F);

pub(crate) struct CaptureGraph {
    pub(crate) graph: IFilterGraph2,
    pub(crate) state: std::sync::Arc<crate::grabber::GrabberState>,
    pub(crate) video_width: i32,
    pub(crate) video_height: i32,
}

/// When true, CaptureGraph::build logs each connection stage's HRESULT to
/// stderr. Set only by --graphtest/--grabtest (and GOOFYCAM_DEBUG=1) so the
/// GUI path stays quiet.
static GRAPH_DEBUG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn graph_debug() -> bool {
    GRAPH_DEBUG.load(std::sync::atomic::Ordering::Relaxed)
        || std::env::var_os("GOOFYCAM_DEBUG").map(|v| v != "0").unwrap_or(false)
}

fn log_stage(stage: &str, hr: HRESULT) {
    if graph_debug() {
        eprintln!("[graphtest] {} hr=0x{:08X} {}", stage, hr.0 as u32, if hr.is_ok() { "OK" } else { "FAILED" });
    }
}

impl CaptureGraph {
    /// Build and run: source -> [converter] -> SampleGrabber -> NullRenderer.
    /// `width`/`height` are the *requested* format size used to size the
    /// callback buffers; the negotiated size is read back after connecting.
    ///
    /// Connect strategy, in order (each verified empirically via
    /// --graphtest):
    ///  1. `SetMediaType` the grabber with the source's *own advertised*
    ///     media type (subtype preserved), then ConnectDirect with that
    ///     exact type. Forcing RGB24 here fails (0x80040207 =
    ///     VFW_E_NO_ACCEPTABLE_TYPES) whenever the source has no RGB
    ///     converter and does not itself emit RGB24 at that size.
    ///  2. Smart `IGraphBuilder::Connect` (raw slot 11) with no SetMediaType
    ///     preference — lets the graph insert converters between source
    ///     and grabber. The grabber then negotiates RGB24 with its
    ///     upstream converter output.
    ///  3. Explicit RGB24 ConnectDirect at the negotiated size (now
    ///     interpreted as a request to the source pin only).
    ///  4. Plain ConnectDirect(None) last resort.
    /// The grabber's connected media type is read back afterwards and the
    /// callback state sized from it; non-RGB connected types mean the
    /// grabber is passing compressed/YUV through — BufferCB frames are
    /// then copied as-is (documented at the BufferCB), which is still
    /// strictly better than the previous hard failure.
    pub(crate) fn build(
        source: &IBaseFilter,
        width: i32,
        height: i32,
    ) -> Result<CaptureGraph, String> {
        // NOTE: negotiate_size() (pin enumeration) is intentionally NOT
        // called before the first Connect anymore: on the OBS virtual cam
        // any source-pin enumeration before Connect correlates with an AV
        // inside Connect (see strategy 0). The requested size is used
        // directly; the true negotiated size is read back from the
        // connected media type after connecting.
        let (width, height) = (width.max(16), height.max(16));
        unsafe {
            let graph: IFilterGraph2 =
                CoCreateInstance(&CLSID_FILTER_GRAPH, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("FilterGraph: {e}"))?;

            let grabber: IBaseFilter =
                CoCreateInstance(&CLSID_SAMPLEGRABBER, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("SampleGrabber: {e}"))?;
            let nullrend: IBaseFilter =
                CoCreateInstance(&CLSID_NULLRENDERER, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("NullRenderer: {e}"))?;

            let Some(sg) = comx::qi(grabber.as_raw(), &IID_ISAMPLEGRABBER) else {
                return Err("ISampleGrabber QI failed".into());
            };

            // ISampleGrabber slots (IUnknown 0-2), per qedit.h:
            //  3 SetOneShot(b)  4 SetMediaType(pmt)  5 GetConnectedMediaType(pmt)
            //  6 SetBufferSamples(b)  7 GetCurrentBuffer(*size, *buf)
            //  8 GetCurrentSample(**)  9 SetCallback(cb, which)
            //
            // CRITICAL (v0.1.5-v0.1.9 "Waiting for frames…" on real cameras):
            // SetCallback was called at slot 3 — which is SetOneShot! The
            // callback was NEVER registered (one-shot mode was silently
            // enabled instead), so BufferCB could never fire: graph runs,
            // camera LED on, zero frames, zero drop logs. Verified against
            // qedit.h method order (SetOneShot, SetMediaType,
            // GetConnectedMediaType, SetBufferSamples, GetCurrentBuffer,
            // GetCurrentSample, SetCallback).
            //
            // Do NOT force RGB24 here up-front (the previous behaviour):
            // SetMediaType(RGB24) makes ConnectDirect demand RGB24 from the
            // source pin, which fails with VFW_E_NO_ACCEPTABLE_TYPES
            // (0x80040207, surfaced by HRESULT via the old error text as
            // "Class not registered") on any source without an internal
            // RGB24 mode at exactly that size. Instead the source's own
            // advertised type (subtype preserved) is preferred below; an
            // RGB24 preference is only applied as a later fallback and is
            // never fatal.
            let fg: IFilterGraph = graph.cast().map_err(|e| format!("FilterGraph QI: {e}"))?;
            let add = |f: &IBaseFilter, name: &str| -> Result<(), String> {
                let w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                fg.AddFilter(f, windows::core::PCWSTR(w.as_ptr()))
                    .map_err(|e| format!("AddFilter({name}): {e}"))
            };
            add(source, "Capture")?;
            add(&grabber, "Grabber")?;
            add(&nullrend, "NullRenderer")?;
            log_stage("AddFilter(source/grabber/nullrenderer)", S_OK);

            // Candidate native types are enumerated LAZILY after strategy 0
            // (see below): enumerating the source pin before the first
            // Connect correlates with the OBS-driver AV. `candidates` is
            // filled on demand by the later strategies.
            let mut candidates: Vec<(VideoFormat, Box<AM_MEDIA_TYPE>)> = Vec::new();

            let state = std::sync::Arc::new(crate::grabber::GrabberState::new(
                width.max(16),
                height.max(16),
                false,
            ));
            let cb = crate::grabber::create_callback(state.clone());
            // which = 1 (BufferCB); SetCallback is slot 9 (see above).
            let hr = comx::call2(sg, 9, cb as usize, 1);
            // The grabber AddRef'd the callback; drop our initial reference.
            comx::release(cb);
            log_stage("SampleGrabber SetCallback(BufferCB)", hr);
            if hr.is_err() {
                comx::release(sg);
                return Err(format!("SampleGrabber SetCallback: 0x{:08X}", hr.0 as u32));
            }

            // BufferCB contract (Microsoft docs): buffering must be enabled
            // with SetBufferSamples(TRUE) or the grabber passes samples
            // straight through and never invokes BufferCB. Without this the
            // graph negotiates/connects and the camera LED turns on, but no
            // frame ever reaches the preview ("Waiting for frames…" forever,
            // and no dropped-frame log because the callback never runs).
            // Slot 6 per ISampleGrabberVtbl (IUnknown 0-2, SetCallback 3,
            // SetMediaType 4, GetConnectedMediaType 5, SetBufferSamples 6).
            let hr_buf = comx::call1(sg, 6, 1usize);
            log_stage("SampleGrabber SetBufferSamples(TRUE)", hr_buf);
            crate::log_crash(&format!(
                "graph build: SetBufferSamples(TRUE) hr=0x{:08X}",
                hr_buf.0 as u32
            ));
            if hr_buf.is_err() {
                comx::release(sg);
                return Err(format!(
                    "SampleGrabber SetBufferSamples: 0x{:08X}",
                    hr_buf.0 as u32
                ));
            }

            if graph_debug() {
                // NB: diagnostic enumeration of the source BEFORE the first
                // Connect correlates with an AV inside the OBS driver's
                // Connect (verified: entry marker logged, no return; fresh
                // pins did not help). The dump is therefore kept AFTER the
                // connect attempts (see post-connect dump below) so the
                // graphtest path exercises the minimal bind->AddFilter->
                // Connect sequence first. Probe mode (no graph) still dumps
                // up-front, which is safe there.
                eprintln!("[graphtest] skipping pre-connect source dump (see comment)");
            }

            // EXPERIMENT (OBS AV isolation): AddFilter was ruled out
            // (RemoveFilter-then-Connect AVs identically). The remaining
            // pre-Connect steps on this path are: bind_device's
            // BindToObject, enumerate_devices (called by graphtest_inner
            // before bind), read_formats (called by graphtest_inner before
            // build — it walks IAMStreamConfig/pin types), negotiate_size
            // (pin enumeration inside build), enumerated_types (pin
            // enumeration), find_input_pin(grabber). The graph_debug dump
            // removal already ruled out Query* probes; this experiment
            // removes the read_formats call in graphtest_inner instead
            // (see graphtest_inner) — build itself no longer enumerates
            // the source before strategy 0 except via negotiate_size +
            // enumerated_types. To fully isolate, strategy 0 below runs
            // BEFORE any source-pin enumeration beyond find_capture_pin.
            // (negotiate_size/enumerated_types happen earlier in build;
            // if the AV persists, they are the next suspects and strategy 0
            // must move above them — tracked in the final report.)

            // Pins are acquired immediately before connecting (the first
            // source enumeration on this path is find_capture_pin itself).
            let mut out_pin = find_capture_pin(source)?;
            let mut sg_in = find_input_pin(&grabber)?;
            if graph_debug() {
                eprintln!("[graphtest] pins acquired out={:p} in={:p}", out_pin.as_raw(), sg_in.as_raw());
            }

            // --- Connect source -> grabber (ordered strategies) -----------
            // NOTE: raw IPin::Connect (pin-to-pin, no graph mediation) was
            // previously tried FIRST here and AVs inside real UVC drivers
            // (deterministic 0xC0000005 on hardware where the graph-mediated
            // path works fine — see crash.log from affected machines: death
            // always inside build(), after rows were built). All strategies
            // below go through the filter graph manager, which is the only
            // supported connection path for capture pins.
            crate::log_crash("graph build: connecting source->grabber (graph-mediated)");
            let mut last_err: Option<HRESULT> = None;
            let mut connected = false;

            // Fill native candidates up front (needed by strategies 1/5b).
            if candidates.is_empty() {
                candidates = enumerated_types(&out_pin);
                candidates.sort_by_key(|(f, _)| {
                    ((f.width as i64 * f.height as i64) - (width.max(1) as i64 * height.max(1) as i64)).abs()
                });
                if graph_debug() {
                    eprintln!("[graphtest] source advertised {} parseable native type(s); nearest={:?}",
                        candidates.len(),
                        candidates.first().map(|(f, _)| (f.width, f.height, f.fps_x100)));
                }
            }

            // Strategy 1 (FIRST): RGB24 negotiation at the requested size.
            // SetMediaType(RGB24) preference + explicit ConnectDirect makes
            // the graph insert a converter (MJPG/YUY2 -> RGB24) when the
            // source has no RGB mode — frames then arrive in the format the
            // callback expects.
            //
            // History: native pass-through used to run FIRST here. It
            // "connects" fine on MJPG/YUY2-only cameras — and then the
            // grabber passes compressed frames through unchanged, which the
            // RGB24 callback drops forever ("Waiting for frames…" with the
            // camera light on, v0.1.7 field report). Native pass-through is
            // now a late fallback only.
            if !connected {
                let (req_w, req_h) = (width.max(16), height.max(16));
                let mut vif0 = VIDEOINFOHEADER::default();
                vif0.bmiHeader.biSize = 40;
                vif0.bmiHeader.biWidth = req_w;
                vif0.bmiHeader.biHeight = req_h;
                vif0.bmiHeader.biPlanes = 1;
                vif0.bmiHeader.biBitCount = 24;
                vif0.bmiHeader.biCompression = 0;
                vif0.bmiHeader.biSizeImage = (req_w * 3 * req_h) as u32;
                vif0.AvgTimePerFrame = 333333;
                let mut mt_prefer = AM_MEDIA_TYPE::default();
                mt_prefer.majortype = MEDIATYPE_VIDEO;
                mt_prefer.subtype = MEDIASUBTYPE_RGB24;
                mt_prefer.formattype = FORMAT_VideoInfo;
                mt_prefer.bFixedSizeSamples = windows::core::BOOL(1);
                mt_prefer.lSampleSize = (req_w * 3 * req_h) as u32;
                mt_prefer.cbFormat = std::mem::size_of::<VIDEOINFOHEADER>() as u32;
                mt_prefer.pbFormat = &mut vif0 as *mut VIDEOINFOHEADER as *mut u8;
                let hr_pref = comx::call1(sg, 4, &mt_prefer as *const AM_MEDIA_TYPE as usize);
                log_stage("SetMediaType(RGB24 preference)", hr_pref);
                if hr_pref.is_err() {
                    last_err = Some(hr_pref);
                }
                let hr_first = fg.ConnectDirect(&out_pin, &sg_in, Some(&mt_prefer as *const AM_MEDIA_TYPE))
                    .map(|_| S_OK)
                    .unwrap_or_else(|e| e.code());
                mt_prefer.pbFormat = std::ptr::null_mut();
                log_stage("ConnectDirect(RGB24 explicit) [first]", hr_first);
                last_err = Some(hr_first);
                connected = hr_first.is_ok();
            }

            // Size verification after Strategy 1 (v0.1.12 fix for
            // "requested 1920x1080, negotiated 640x480"): on Sunplus-class
            // drivers the direct RGB24 ConnectDirect *succeeds* but the
            // source pin down-negotiates to its small RGB mode, so strategy
            // 2 (converter insertion at native res) never got a chance.
            // If strategy 1 connected at the wrong size, disconnect and
            // force the smart-connect path below; if that fails or also
            // down-negotiates, restore the strategy-1 connection.
            let mut strat1_type: Option<Box<AM_MEDIA_TYPE>> = None;
            if connected {
                let neg = negotiated_size(sg);
                log_stage(
                    &format!("negotiated-after-strategy1={}x{}", neg.0, neg.1),
                    S_OK,
                );
                crate::log_crash(&format!(
                    "graph build: strategy1 negotiated {}x{} (requested {}x{})",
                    neg.0,
                    neg.1,
                    width.max(16),
                    height.max(16)
                ));
                if neg != (width.max(16), height.max(16)) && neg.0 > 0 {
                    // Remember the strategy-1 type so we can restore it.
                    strat1_type = Some(Box::new(mt_rgb_prefer(width.max(16), height.max(16))));
                    let _ = fg.Disconnect(&out_pin);
                    let _ = fg.Disconnect(&sg_in);
                    // Clear the RGB24 preference pin on the grabber so the
                    // smart connect is free to insert a converter fed by the
                    // source's native (MJPG) type at the requested size.
                    let _ = comx::call1(sg, 4, std::ptr::null::<AM_MEDIA_TYPE>() as usize);
                    connected = false;
                    crate::log_crash("graph build: strategy1 down-negotiated; trying smart connect");
                }
            }

            // Strategy 2: smart Connect (IGraphBuilder slot 11) — inserts a
            // converter if needed. The RGB24 preference from strategy 1 is
            // still set on the grabber, so an inserted converter feeds RGB.
            // Pins must belong to filters already in the graph (they do).
            // Retry loop covers a partial first attempt leaving pins busy.
            if !connected {
                for attempt in 0..2 {
                    let hr = connect_smart(&graph, &out_pin, &sg_in);
                    log_stage(&format!("Connect(smart slot11) attempt{}", attempt + 1), hr);
                    last_err = Some(hr);
                    if hr.is_ok() {
                        connected = true;
                        break;
                    }
                    // Best-effort cleanup of any half-connection.
                    let _ = fg.Disconnect(&out_pin);
                    let _ = fg.Disconnect(&sg_in);
                }
            }

            // If the forced smart connect failed (or we never forced it
            // because strategy 1 was fine) but strategy 1 down-negotiated,
            // restore strategy 1 so we at least have a working preview at
            // the lower size rather than no preview at all.
            if !connected {
                if let Some(saved) = strat1_type.as_ref() {
                    let hr_pref = comx::call1(sg, 4, saved.as_ref() as *const AM_MEDIA_TYPE as usize);
                    log_stage("restore SetMediaType(RGB24)", hr_pref);
                    let hr2 = fg.ConnectDirect(&out_pin, &sg_in, Some(saved.as_ref() as *const AM_MEDIA_TYPE))
                        .map(|_| S_OK)
                        .unwrap_or_else(|e| e.code());
                    log_stage("restore ConnectDirect(RGB24)", hr2);
                    last_err = Some(hr2);
                    connected = hr2.is_ok();
                    if connected {
                        crate::log_crash("graph build: restored strategy1 connection");
                    }
                }
            }

            // Strategy 1b: native pass-through (source's own advertised
            // type, subtype preserved). Connects on MJPG/YUY2-only cameras
            // but delivers compressed frames the callback cannot use —
            // last resort only (app still opens the camera; dropped frames
            // are counted/logged by the callback).
            for (f, native) in candidates.iter().take(4) {
                if connected {
                    break;
                }
                let hr1 = comx::call1(sg, 4, native.as_ref() as *const AM_MEDIA_TYPE as usize);
                log_stage(&format!("SetMediaType(native {}x{} sub={:08X})", f.width, f.height, f.subtype_fourcc), hr1);
                if hr1.is_err() {
                    last_err = Some(hr1);
                    continue;
                }
                let hr2 = fg.ConnectDirect(&out_pin, &sg_in, Some(native.as_ref() as *const AM_MEDIA_TYPE))
                    .map(|_| S_OK)
                    .unwrap_or_else(|e| e.code());
                log_stage(&format!("ConnectDirect(native {}x{})", f.width, f.height), hr2);
                if hr2.is_ok() {
                    connected = true;
                    break;
                }
                last_err = Some(hr2);
            }

            // Strategy 3: explicit RGB24 ConnectDirect at negotiated size.
            // Prefer an RGB24-preference SetMediaType first; if that fails,
            // still try the explicit ConnectDirect (some sources honour the
            // type on the pin even when the grabber rejected it stand-alone).
            if !connected {
                let (req_w, req_h) = (width.max(16), height.max(16));
                let mut vif = VIDEOINFOHEADER::default();
                vif.bmiHeader.biSize = 40;
                vif.bmiHeader.biWidth = req_w;
                vif.bmiHeader.biHeight = req_h;
                vif.bmiHeader.biPlanes = 1;
                vif.bmiHeader.biBitCount = 24;
                vif.bmiHeader.biCompression = 0;
                vif.bmiHeader.biSizeImage = (req_w * 3 * req_h) as u32;
                vif.AvgTimePerFrame = 333333;
                let mut mt_rgb = AM_MEDIA_TYPE::default();
                mt_rgb.majortype = MEDIATYPE_VIDEO;
                mt_rgb.subtype = MEDIASUBTYPE_RGB24;
                mt_rgb.formattype = FORMAT_VideoInfo;
                mt_rgb.bFixedSizeSamples = windows::core::BOOL(1);
                mt_rgb.lSampleSize = (req_w * 3 * req_h) as u32;
                mt_rgb.cbFormat = std::mem::size_of::<VIDEOINFOHEADER>() as u32;
                mt_rgb.pbFormat = &mut vif as *mut VIDEOINFOHEADER as *mut u8;
                let hr1 = comx::call1(sg, 4, &mt_rgb as *const AM_MEDIA_TYPE as usize);
                log_stage("SetMediaType(RGB24 fallback)", hr1);
                let hr2 = fg.ConnectDirect(&out_pin, &sg_in, Some(&mt_rgb as *const AM_MEDIA_TYPE))
                    .map(|_| S_OK)
                    .unwrap_or_else(|e| e.code());
                mt_rgb.pbFormat = std::ptr::null_mut();
                log_stage("ConnectDirect(RGB24 explicit)", hr2);
                last_err = Some(hr2);
                if hr2.is_ok() {
                    connected = true;
                } else {
                    // Clear any pinned preference so strategy 4 is unbiased.
                    let _ = comx::call1(sg, 4, std::ptr::null::<AM_MEDIA_TYPE>() as usize);
                }
            }

            // Strategy 4: plain ConnectDirect(None).
            if !connected {
                let hr = fg.ConnectDirect(&out_pin, &sg_in, None)
                    .map(|_| S_OK)
                    .unwrap_or_else(|e| e.code());
                log_stage("ConnectDirect(None)", hr);
                last_err = Some(hr);
                connected = hr.is_ok();
            }

            // (Strategies 5/5b — raw IPin::Connect — removed: they AV inside
            // real UVC drivers. Graph-mediated connects above are the only
            // supported path for capture pins.)

            if graph_debug() && connected {
                // Post-connect dump only (see pre-connect comment): safe now
                // that the pins are connected; shows the negotiated types a
                // connected pin enumerates (often non-empty, unlike the
                // unconnected state on these virtual cams).
                unsafe { dump_filter_pins(source, "graphtest-source-postconnect") };
            }

            if !connected {
                let code = last_err.map(|h| h.0 as u32).unwrap_or(0);
                for (_, native) in candidates.drain(..) {
                    let mut b = native;
                    free_media_type_values(&mut b);
                }
                comx::release(sg);
                return Err(format!(
                    "Connect(source->grabber) failed at every strategy; last HRESULT=0x{code:08X} (0x80040207=VFW_E_NO_ACCEPTABLE_TYPES)"
                ));
            }
            log_stage("Connect(source->grabber)", S_OK);
            crate::log_crash("graph build: source->grabber connected");

            // Negotiated format tells us the real frame size + orientation.
            // NOTE: formattype may be VideoInfo2 here too — use the layout-
            // aware reader (the old code only accepted VideoInfo and read
            // garbage dimensions for VideoInfo2 connections).
            //
            // CRITICAL (v0.1.5/v0.1.6 crash on real cameras): per Microsoft
            // docs, GetConnectedMediaType takes `AM_MEDIA_TYPE *pType` — a
            // CALLER-ALLOCATED struct it copies into. The old code passed
            // `AM_MEDIA_TYPE**`, so the grabber wrote 88 bytes over an
            // 8-byte stack slot; only reachable when a connect actually
            // succeeds (real camera), hence deterministic AV after
            // "source->grabber connected" on hardware, never on the virtual
            // cams here (their connects fail first).
            let (mut vw, mut vh) = (width.max(16), height.max(16));
            let mut conn = AM_MEDIA_TYPE::default();
            let hr_conn = comx::call1(sg, 5, &mut conn as *mut _ as usize);
            log_stage("GetConnectedMediaType", hr_conn);
            if hr_conn.is_ok() {
                if graph_debug() {
                    eprintln!("[graphtest] connected type major={} sub={} fmt={} cb={}",
                        guid_label(&conn.majortype), guid_label(&conn.subtype), guid_label(&conn.formattype), conn.cbFormat);
                }
                if let Some(f) = parse_media_format(&conn, 0) {
                    vw = f.width;
                    vh = f.height;
                    state.top_down.store(format_is_top_down(&conn), std::sync::atomic::Ordering::Relaxed);
                }
                // Caller owns the copied struct (ours, on the stack); only
                // the format block inside it is CoTaskMem and must be freed.
                if !conn.pbFormat.is_null() {
                    windows::Win32::System::Com::CoTaskMemFree(Some(conn.pbFormat as *const c_void));
                    conn.pbFormat = std::ptr::null_mut();
                }
                // pUnk in the copied struct is NOT ours to release blindly:
                // GetConnectedMediaType copies the pin's type without an
                // AddRef contract we can rely on across drivers — drop the
                // local handle WITHOUT releasing (leak-at-exit is harmless
                // here; releasing a borrowed pointer is not).
                let _ = std::mem::replace(
                    &mut conn.pUnk,
                    std::mem::ManuallyDrop::new(None),
                );
                crate::log_crash(&format!(
                    "graph build: negotiated grabber input {}x{} subtype={:08X} top_down={}",
                    vw,
                    vh,
                    conn.subtype.data1,
                    state.top_down.load(std::sync::atomic::Ordering::Relaxed)
                ));
            } else {
                crate::log_crash("graph build: GetConnectedMediaType failed; using requested size");
            }
            state.width.store(vw, std::sync::atomic::Ordering::Relaxed);
            state.height.store(vh, std::sync::atomic::Ordering::Relaxed);
            if graph_debug() {
                eprintln!("[graphtest] negotiated grabber input {}x{} top_down={}", vw, vh, state.top_down.load(std::sync::atomic::Ordering::Relaxed));
            }

            crate::log_crash("graph build: freeing candidate media types");
            // Free the native candidates now (connects done with them).
            // These are our own clones (CoTaskMem format blocks, null pUnk),
            // so this cannot touch driver memory.
            for (_, native) in candidates.drain(..) {
                let mut b = native;
                free_media_type_values(&mut b);
            }
            crate::log_crash("graph build: candidates freed");

            crate::log_crash("graph build: connecting grabber->nullrenderer");
            let sg_out = find_output_pin(&grabber)?;
            let nr_in = find_input_pin(&nullrend)?;
            {
                let hr = connect_smart(&graph, &sg_out, &nr_in);
                log_stage("Connect(grabber->null) smart", hr);
                if hr.is_err() {
                    let hr2 = fg.ConnectDirect(&sg_out, &nr_in, None)
                        .map(|_| S_OK)
                        .unwrap_or_else(|e| e.code());
                    log_stage("Connect(grabber->null) direct", hr2);
                    if hr2.is_err() {
                        comx::release(sg);
                        return Err(format!("Connect(grabber->null): 0x{:08X}", hr2.0 as u32));
                    }
                }
            }

            comx::release(sg);

            Ok(CaptureGraph {
                graph,
                state,
                video_width: vw,
                video_height: vh,
            })
        }
    }

    pub(crate) fn run(&self) -> Result<(), String> {
        unsafe {
            let ctl: IMediaControl = self
                .graph
                .cast()
                .map_err(|e| format!("IMediaControl QI: {e}"))?;
            // IMediaControl::Run is slot 7 (inherits IDispatch: slots 0-6
            // are IUnknown+IDispatch). Raw call avoids vtable-layout doubt.
            let hr = comx::call0(ctl.as_raw(), 7);
            if hr.is_err() {
                return Err(format!("Run: 0x{:08X}", hr.0 as u32));
            }
            Ok(())
        }
    }

    pub(crate) fn stop(&self) {
        unsafe {
            if let Ok(ctl) = self.graph.cast::<IMediaControl>() {
                let _ = comx::call0(ctl.as_raw(), 9); // Stop = slot 9
            }
        }
    }
}

impl Drop for CaptureGraph {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Enumerate pins with owned takes (no stale-slot clones): each Next fills
/// a fresh slot; `take()` moves the interface out so the next Next cannot
/// overwrite/Release a pin we still hold. The previous `[None;1]` + clone
/// pattern returned a *second* owned reference while the array slot still
/// owned the first; on drivers that reuse pin objects (OBS virtual cam
/// returns the same pin instance from every enumeration) the later Release
/// of the array slot after Connect corrupted the live pin -> AV inside
/// the driver's Connect. Always take, never clone-and-leave.
unsafe fn enum_pins_taken(filter: &IBaseFilter) -> Result<Vec<IPin>, String> {
    let en = filter.EnumPins().map_err(|e| format!("EnumPins: {e}"))?;
    let mut out: Vec<IPin> = Vec::new();
    loop {
        let mut slot: [Option<IPin>; 1] = [None];
        let mut fetched = 0u32;
        let hr = en.Next(&mut slot, Some(&mut fetched));
        if hr.is_err() || fetched == 0 {
            break;
        }
        if let Some(pin) = slot[0].take() {
            out.push(pin);
        }
    }
    Ok(out)
}

unsafe fn find_output_pin(filter: &IBaseFilter) -> Result<IPin, String> {
    for pin in enum_pins_taken(filter)? {
        if pin.QueryDirection() == Ok(PINDIR_OUTPUT) {
            return Ok(pin);
        }
    }
    Err("no output pin on capture source".into())
}

unsafe fn find_input_pin(filter: &IBaseFilter) -> Result<IPin, String> {
    for pin in enum_pins_taken(filter)? {
        if pin.QueryDirection() == Ok(PINDIR_INPUT) {
            return Ok(pin);
        }
    }
    Err("no input pin on renderer".into())
}

/// Smart-connect via IGraphBuilder::Connect. Slot math (strmif.h verified
/// line-by-line: IFilterGraphVtbl lists QueryInterface/AddRef/Release then
/// AddFilter, RemoveFilter, EnumFilters, FindFilterByName, ConnectDirect,
/// Reconnect, Disconnect, SetDefaultSyncSource = slots 3-10; IGraphBuilder
/// : public IFilterGraph adds Connect as its first method => slot 11;
/// IFilterGraph2 : public IGraphBuilder inherits the same prefix, so the
/// slot is identical on the FilterGraph2 vtable used here). Returns the
/// HRESULT so --graphtest can report the exact failing code.
unsafe fn connect_smart(graph: &IFilterGraph2, out_pin: &IPin, in_pin: &IPin) -> HRESULT {
    comx::call2(
        graph.as_raw(),
        11,
        out_pin.as_raw() as usize,
        in_pin.as_raw() as usize,
    )
}

/// Read the grabber's currently negotiated input size via
/// GetConnectedMediaType (slot 5, caller-allocated AM_MEDIA_TYPE*).
/// Returns (0,0) when not connected / unreadable. Frees only the
/// CoTaskMem format block (same ownership rules as the readback in build).
unsafe fn negotiated_size(sg: *mut c_void) -> (i32, i32) {
    let mut conn = AM_MEDIA_TYPE::default();
    let hr = comx::call1(sg, 5, &mut conn as *mut _ as usize);
    if hr.is_err() {
        return (0, 0);
    }
    let size = parse_media_format(&conn, 0)
        .map(|f| (f.width, f.height))
        .unwrap_or((0, 0));
    if !conn.pbFormat.is_null() {
        windows::Win32::System::Com::CoTaskMemFree(Some(conn.pbFormat as *const c_void));
        conn.pbFormat = std::ptr::null_mut();
    }
    let _ = std::mem::replace(&mut conn.pUnk, std::mem::ManuallyDrop::new(None));
    size
}

/// Build an owned RGB24 preference media type at (w,h). The format block
/// is Box::leak'd Rust heap — it must NEVER be passed to CoTaskMemFree
/// (that would corrupt the heap); reclaim it with Box::from_raw after use
/// (or simply let the ~88 bytes leak per graph build, which is what the
/// current restore path does). Used to restore the strategy-1 connection
/// after a failed smart-connect retry.
fn mt_rgb_prefer(w: i32, h: i32) -> AM_MEDIA_TYPE {
    let mut vif = Box::new(VIDEOINFOHEADER::default());
    vif.bmiHeader.biSize = 40;
    vif.bmiHeader.biWidth = w.max(16);
    vif.bmiHeader.biHeight = h.max(16);
    vif.bmiHeader.biPlanes = 1;
    vif.bmiHeader.biBitCount = 24;
    vif.bmiHeader.biCompression = 0;
    vif.bmiHeader.biSizeImage = (w.max(16) * 3 * h.max(16).max(16)) as u32;
    vif.AvgTimePerFrame = 333333;
    let pb = Box::leak(vif) as *mut VIDEOINFOHEADER as *mut u8;
    let mut mt = AM_MEDIA_TYPE::default();
    mt.majortype = MEDIATYPE_VIDEO;
    mt.subtype = MEDIASUBTYPE_RGB24;
    mt.formattype = FORMAT_VideoInfo;
    mt.bFixedSizeSamples = windows::core::BOOL(1);
    mt.lSampleSize = (w.max(16) * 3 * h.max(16).max(16)) as u32;
    mt.cbFormat = std::mem::size_of::<VIDEOINFOHEADER>() as u32;
    mt.pbFormat = pb;
    mt
}

/// Remove now-unused VMR9-era constants (kept referenced to avoid dead-code
/// churn; the preview path is the SampleGrabber above).
#[allow(dead_code)]
fn _unused_graph_consts() {
    let _ = (CLSID_VMR9, IID_IVMRWindowlessControl9, IID_IVMRFilterConfig9,
             MEDIASUBTYPE_RGB32, VMR9_MODE_WINDOWLESS, VMR9AR_LETTERBOX);
}

// --- Software frames / effects ----------------------------------------------

/// A captured RGB24 frame (top-down rows).
#[derive(Clone)]
pub(crate) struct Frame {
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) rgb: Vec<u8>,
}

pub(crate) fn apply_effect(frame: &mut Frame, effect: Effect) {
    match effect {
        Effect::None => {}
        Effect::Grayscale => {
            for px in frame.rgb.chunks_exact_mut(3) {
                let y = (px[0] as u32 * 299 + px[1] as u32 * 587 + px[2] as u32 * 114) / 1000;
                px[0] = y as u8;
                px[1] = y as u8;
                px[2] = y as u8;
            }
        }
        Effect::Invert => {
            for b in frame.rgb.iter_mut() {
                *b = 255 - *b;
            }
        }
        Effect::Sepia => {
            for px in frame.rgb.chunks_exact_mut(3) {
                let (r, g, bl) = (px[0] as u32, px[1] as u32, px[2] as u32);
                px[0] = ((r * 393 + g * 769 + bl * 189) / 1000).min(255) as u8;
                px[1] = ((r * 349 + g * 686 + bl * 168) / 1000).min(255) as u8;
                px[2] = ((r * 272 + g * 534 + bl * 131) / 1000).min(255) as u8;
            }
        }
    }
}

/// Graph test mode (`--graphtest`): build + run the capture graph for one
/// device, sleep ~2s, report frames_received, stop. Exit 0 iff frames flowed.
pub(crate) fn graphtest() -> i32 {
    graphtest_index(0)
}

pub(crate) fn graphtest_index(index: usize) -> i32 {
    GRAPH_DEBUG.store(true, std::sync::atomic::Ordering::Relaxed);
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
    }
    let code = graphtest_inner(index);
    unsafe {
        windows::Win32::System::Com::CoUninitialize();
    }
    code
}

fn graphtest_inner(index: usize) -> i32 {
    let devices = enumerate_devices();
    println!("graphtest: devices={} target_index={}", devices.len(), index);
    if devices.is_empty() {
        eprintln!("[graphtest] no devices");
        return 2;
    }
    if index >= devices.len() {
        eprintln!("[graphtest] index {} out of range ({} devices)", index, devices.len());
        return 2;
    }
    let bound = match bind_device(index) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("[graphtest] bind failed: {e}");
            return 2;
        }
    };
    println!("graphtest: device[{}] name={:?}", index, bound.friendly_name);
    // Deliberately NO read_formats() here: on the OBS virtual cam, walking
    // the source's format interfaces before the first Connect correlates
    // with an AV inside Connect (see build()). Request the common
    // 1280x720 and let build() negotiate from the connected type.
    let (w, h) = (1280, 720);
    println!("graphtest: requesting {}x{}", w, h);
    let graph = match CaptureGraph::build(&bound.filter, w, h) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("[graphtest] BUILD FAILED: {e}");
            println!("graphtest: build_error={e}");
            println!("frames_received=0");
            return 1;
        }
    };
    println!("graphtest: built {}x{} (state {}x{})", graph.video_width, graph.video_height,
        graph.state.width.load(std::sync::atomic::Ordering::Relaxed),
        graph.state.height.load(std::sync::atomic::Ordering::Relaxed));
    match graph.run() {
        Ok(()) => println!("[graphtest] Run OK"),
        Err(e) => {
            eprintln!("[graphtest] RUN FAILED: {e}");
            println!("graphtest: run_error={e}");
            println!("frames_received=0");
            return 1;
        }
    }
    // Let frames flow; sample the counter mid-flight too for evidence.
    std::thread::sleep(std::time::Duration::from_millis(1000));
    let mid = graph.state.frames_received.load(std::sync::atomic::Ordering::Relaxed);
    println!("[graphtest] frames_received@1s={mid}");
    std::thread::sleep(std::time::Duration::from_millis(1000));
    let total = graph.state.frames_received.load(std::sync::atomic::Ordering::Relaxed);
    graph.stop();
    println!("frames_received={total}");
    if total > 0 { 0 } else { 1 }
}

/// Probe mode: enumerate devices and dump property/format info without
/// starting any graph (never touches the camera LED).
pub(crate) fn probe() -> i32 {
    unsafe {
        // COM must be initialized on this thread before CoCreateInstance.
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
    }
    let code = probe_inner();
    unsafe {
        windows::Win32::System::Com::CoUninitialize();
    }
    code
}

fn probe_inner() -> i32 {
    let devices = enumerate_devices();
    println!("devices={}", devices.len());
    for (i, d) in devices.iter().enumerate() {
        println!(
            "device[{i}] name=\"{}\" path=\"{}\"",
            d.friendly_name, d.display_name
        );
        match bind_device(i) {
            Ok(bound) => {
                let props = read_properties(&bound.filter);
                println!("  properties={}", props.len());
                for p in &props {
                    println!(
                        "    {:?}: min={} max={} step={} default={} value={} flags={}",
                        p.id, p.min, p.max, p.step, p.default, p.value, p.flags
                    );
                }
                let formats = read_formats(&bound.filter);
                println!("  formats={}", formats.len());
                for f in &formats {
                    println!("    {}", f.label());
                }
                if formats.is_empty() {
                    // Empirical fallback dump: every pin + media type, so a
                    // future formats=0 regression is diagnosable from the
                    // probe output alone (stderr; probemode only).
                    unsafe {
                        dump_filter_pins(&bound.filter, &format!("device[{i}] {}", d.friendly_name));
                        dump_streamconfig(&bound.filter, &format!("device[{i}]"));
                    }
                }
            }
            Err(e) => println!("  bind error: {e}"),
        }
    }
    0
}
