//! GoofyCam main window — clean dark control panel.
//!
//! Layout: header (title + live status), left control rail (device, format,
//! effect, Zoom, scrolling property cards), large preview pane on the right,
//! and a slim status bar. Property sliders are grouped under Camera / Image
//! section headers inside a vertically scrolling panel; hardware Zoom gets
//! its own emphasized card on top, with a digital-crop fallback slider
//! underneath when the camera has no optical Zoom.
//!
//! Preview frames arrive from the SampleGrabber tap (see `grabber.rs`);
//! effects + digital crop are applied here and drawn with GDI.

use std::ffi::c_void;
use std::sync::atomic::Ordering;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawFocusRect, DrawTextW,
    Ellipse, EndPaint, FillRect, GetDC, GetStockObject, InvalidateRect, ReleaseDC, RoundRect,
    SelectObject,
    SetBkColor, SetBkMode, SetTextColor, StretchDIBits, TextOutW, UpdateWindow, BITMAPINFOHEADER,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DEFAULT_QUALITY, DIB_RGB_COLORS,
    DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_PITCH, FONT_QUALITY,
    FONT_WEIGHT, FW_BOLD, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, HGDIOBJ, LineTo, MoveToEx,
    NULL_BRUSH, ScreenToClient, UpdateWindow as GdiUpdateWindow,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Controls::{ODT_COMBOBOX, ODT_LISTBOX};
// Window subclassing (comctl32) — the crate exposes these under the
// Win32_UI_Shell feature, which this crate doesn't enable; declaring the
// three entry points directly keeps Cargo.toml untouched.
type SUBCLASSPROC = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM, usize, usize) -> LRESULT;
#[link(name = "comctl32")]
extern "system" {
    fn SetWindowSubclass(hwnd: HWND, pfn_subclass: SUBCLASSPROC, uid: usize, refdata: usize) -> i32;
    fn DefSubclassProc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;
    fn RemoveWindowSubclass(hwnd: HWND, pfn_subclass: SUBCLASSPROC, uid: usize) -> i32;
}
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ChildWindowFromPoint, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetCursorPos, GetDlgCtrlID, GetMessageW, GetParent, GetScrollInfo,
    GetWindowLongPtrW, IDOK, IsDialogMessageW, LoadCursorW, MessageBoxW, PostQuitMessage,
    RegisterClassExW, SetWindowLongPtrW, SCROLLINFO, SetWindowPos, SetWindowTextW,
    ShowWindow, TranslateMessage, CW_USEDEFAULT, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW,
    GWLP_USERDATA, IDC_ARROW, MB_DEFBUTTON2, MB_ICONWARNING, MB_OKCANCEL,
    MSG, SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBTRACK, SB_TOP,
    SCROLLBAR_CONSTANTS, SIF_ALL, SIF_PAGE, SIF_POS, SIF_RANGE, SIF_TRACKPOS, SW_SHOW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLOREDIT,
    WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_ERASEBKGND,
    WM_GETDLGCODE, WM_GETMINMAXINFO, WM_HSCROLL, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MEASUREITEM, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
    WM_SETFOCUS, WM_SIZE, WM_TIMER, WM_VSCROLL, WNDCLASSEXW, WS_BORDER, WS_CHILD,
    WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
};

use crate::directshow::{
    self, apply_effect, bind_device, enumerate_devices, read_formats, read_properties, set_property,
    BoundDevice, CaptureGraph, DeviceEntry, Frame,
};
use crate::models::{CamCtrl, Effect, PropId, PropertyInfo, PropertyState, Settings, VideoFormat};
use crate::settings;

// --- control ids -----------------------------------------------------------
const IDC_DEVICE: i32 = 1001;
const IDC_FORMAT: i32 = 1002;
const IDC_EFFECT: i32 = 1003;
const IDC_PREVIEW: i32 = 1004;
const IDC_STATUS: i32 = 1005;
const IDC_REFRESH: i32 = 1006;
const IDC_RESET: i32 = 1007;
const IDC_STARTSTOP: i32 = 1008;
const IDC_SNAPSHOT: i32 = 1009;
const IDC_DZOOM: i32 = 1010;
const IDC_DZOOM_VAL: i32 = 1011;
const IDC_PRESET: i32 = 1014;
const IDC_PRESET_SAVE: i32 = 1015;
const IDC_PRESET_DELETE: i32 = 1016;
const IDC_SAVE: i32 = 1017;
const IDC_UPDATE: i32 = 1018;
const IDC_PRESET_NAME: i32 = 1019;
const IDC_PROPS: i32 = 1013;
const IDC_PROP_BASE: i32 = 2000;
const PREVIEW_TIMER: usize = 1;
const INIT_TIMER: usize = 2; // one-shot deferred device init (see wnd_proc)

// custom slider notification codes (sent as WM_HSCROLL to the parent;
// numeric values deliberately match the classic trackbar codes the
// handlers were written against)
const SCROLL_CMD_LINEUP: i32 = 0; // SB_LINEUP
const SCROLL_CMD_LINEDOWN: i32 = 1; // SB_LINEDOWN
const SCROLL_CMD_PAGEUP: i32 = 2; // SB_PAGEUP
const SCROLL_CMD_PAGEDOWN: i32 = 3; // SB_PAGEDOWN
const SCROLL_CMD_THUMBTRACK: i32 = 5; // SB_THUMBTRACK (while dragging/keys)
const SCROLL_CMD_TOP: i32 = 6; // SB_TOP (Home)
const SCROLL_CMD_BOTTOM: i32 = 7; // SB_BOTTOM (End)
const SCROLL_CMD_ENDSCROLL: i32 = 8; // SB_ENDSCROLL (on release / dblclick)
// virtual-key codes
const VK_LEFT: i32 = 0x25;
const VK_RIGHT: i32 = 0x27;
const VK_UP: i32 = 0x26;
const VK_DOWN: i32 = 0x28;
const VK_HOME: i32 = 0x24;
const VK_END: i32 = 0x23;
const VK_PRIOR: i32 = 0x21; // PageUp
const VK_NEXT: i32 = 0x22; // PageDown
// combo messages
const CB_ADDSTRING: u32 = 0x143;
const CB_RESETCONTENT: u32 = 0x14B;
const CB_GETCURSEL: u32 = 0x147;
const CB_SETCURSEL: u32 = 0x14E;
const CBN_SELCHANGE: u32 = 1;
// button messages
const BS_OWNERDRAW: u32 = 0x0000000B;
// combo box styles (low nibble of the window style)
const CBS_DROPDOWNLIST: u32 = 0x0003; // read-only selection field (no edit control)
const CBS_OWNERDRAWFIXED: u32 = 0x0010; // app paints field + dropdown items (WM_DRAWITEM)
const CBS_HASSTRINGS: u32 = 0x0200;
// WM_MOUSELEAVE (0x02A3) is sent by TrackMouseEvent; used for button hover.
const WM_MOUSELEAVE: u32 = 0x02A3;
// owner-draw button states (DRAWITEMSTRUCT.itemState bits)
const ODS_SELECTED: u32 = 0x0001;
const ODS_FOCUS: u32 = 0x0010;
const ODS_DISABLED: u32 = 0x0004;

// --- palette ---------------------------------------------------------------
const C_BG: (u8, u8, u8) = (11, 15, 20);
const C_CARD: (u8, u8, u8) = (22, 29, 39);
const C_CARD2: (u8, u8, u8) = (28, 37, 49);
const C_BORDER: (u8, u8, u8) = (42, 55, 71);
const C_TEXT: (u8, u8, u8) = (234, 242, 248);
const C_MUTED: (u8, u8, u8) = (156, 173, 190);
const C_ACCENT: (u8, u8, u8) = (45, 212, 191);
const C_ACCENT2: (u8, u8, u8) = (56, 189, 248);
const C_ACCENT_D: (u8, u8, u8) = (20, 140, 126);
// Pressed accent fill: 5.90:1 with dark text (8,32,28) — the old (20,140,126)
// failed contrast at 4.12:1.
const C_ACCENT_PRESS: (u8, u8, u8) = (30, 170, 155);
// Raised button fills vs card (22,29,39): separation comes from these steps,
// never from an outline.
const C_BTN: (u8, u8, u8) = (40, 52, 68);
const C_BTNHOV: (u8, u8, u8) = (54, 68, 86);
const C_BTNDOWN: (u8, u8, u8) = (32, 42, 55);
const C_BTNDISABLED: (u8, u8, u8) = (28, 36, 48);
const C_INPUT: (u8, u8, u8) = (36, 47, 62);
const C_LIST_BG: (u8, u8, u8) = (30, 39, 52);
const C_ACCENT_TEXT: (u8, u8, u8) = (8, 32, 28);
const C_PREVIEW: (u8, u8, u8) = (13, 18, 25);
const C_DISABLED_TEXT: (u8, u8, u8) = (92, 104, 118);
const C_TRACK: (u8, u8, u8) = (42, 55, 71);

fn crgb(c: (u8, u8, u8)) -> windows::Win32::Foundation::COLORREF {
    windows::Win32::Foundation::COLORREF(((c.2 as u32) << 16) | ((c.1 as u32) << 8) | c.0 as u32)
}

fn send(hwnd: HWND, msg: u32, wp: usize, lp: isize) -> LRESULT {
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(LPARAM(lp)))
    }
}

fn gdi_rgb(c: (u8, u8, u8)) -> windows::Win32::Foundation::COLORREF {
    crgb(c)
}

// --- fonts (created once, scaled by DPI) -----------------------------------
struct Fonts {
    title: HFONT,
    semibold: HFONT,
    normal: HFONT,
    small: HFONT,
    mono: HFONT,
}

fn make_fonts(dpi: u32) -> Fonts {
    let s = |pt: i32| -((pt * dpi as i32 + 36) / 72);
    let mk = |px: i32, weight: FONT_WEIGHT, name: &str| -> HFONT {
        let w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            CreateFontW(
                px,
                0,
                0,
                0,
                weight.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(DEFAULT_CHARSET.0),
                FONT_OUTPUT_PRECISION(OUT_DEFAULT_PRECIS.0),
                FONT_CLIP_PRECISION(CLIP_DEFAULT_PRECIS.0),
                FONT_QUALITY(DEFAULT_QUALITY.0),
                FONT_PITCH(DEFAULT_PITCH.0).0 as u32,
                PCWSTR(w.as_ptr()),
            )
        }
    };
    Fonts {
        title: mk(s(15), FW_BOLD, "Segoe UI Semibold"),
        semibold: mk(s(10), FW_SEMIBOLD, "Segoe UI Semibold"),
        normal: mk(s(10), FW_NORMAL, "Segoe UI"),
        small: mk(s(9), FW_NORMAL, "Segoe UI"),
        mono: mk(s(10), FW_NORMAL, "Consolas"),
    }
}

struct PropRow {
    info: PropertyInfo,
    slider: HWND,
    auto_toggle: HWND,
    auto: bool,
    y: i32, // y offset within the scrolling content
    height: i32,
    emphasize: bool,
}

struct SliderData {
    min: i32,
    max: i32,
    step: i32,
    value: i32,
    default: i32,
    hot: bool,
    pressed: bool,
    focused: bool,
}

struct AppState {
    hwnd: HWND,
    dpi: u32,
    fonts: Fonts,
    /// Cached solid brush for WM_CTLCOLOREDIT (must outlive the call) —
    /// the preset-name EDIT. Owner-drawn combos paint their own fills, so
    /// no other control surface needs this.
    brush_input: HBRUSH,
    /// HWND of the button currently under the cursor (hover), as usize
    /// (0 = none). Set/cleared by wnd_proc WM_MOUSEMOVE / WM_MOUSELEAVE.
    hot_btn: usize,
    settings: Settings,
    devices: Vec<DeviceEntry>,
    bound: Option<BoundDevice>,
    graph: Option<CaptureGraph>,
    properties: Vec<PropertyInfo>,
    formats: Vec<VideoFormat>,
    rows: Vec<PropRow>,
    section_headers: Vec<(i32, String)>,
    selected_format: usize,
    effect: Effect,
    digital_zoom: i32, // percent, 100 = off
    preview_hwnd: HWND,
    props_hwnd: HWND,
    props_scroll: i32,
    props_content_h: i32,
    status_text: String,
    device_combo: HWND,
    format_combo: HWND,
    effect_combo: HWND,
    dzoom_slider: HWND,
    preset_combo: HWND,
    preset_name_edit: HWND,
    update_btn: HWND,
    update_url: Option<String>,
    update_asset: Option<crate::update::ReleaseAsset>,
    update_version: Option<String>,
    update_busy: bool,
    startstop_btn: HWND,
    refresh_btn: HWND,
    reset_btn: HWND,
    snap_btn: HWND,
    running: bool,
    last_frame_count: u64,
}

impl AppState {
    fn sc(&self, v: i32) -> i32 {
        (v * self.dpi as i32 / 96).max(1)
    }

    fn current_key(&self) -> String {
        self.bound
            .as_ref()
            .map(|b| {
                if !b.display_name.is_empty() {
                    b.display_name.clone()
                } else {
                    b.friendly_name.clone()
                }
            })
            .unwrap_or_default()
    }

    fn set_status(&mut self, text: &str) {
        self.status_text = text.to_string();
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn save_profile(&mut self) {
        let key = self.current_key();
        if key.is_empty() {
            return;
        }
        self.settings.last_camera_key = key.clone();
        let fmt_label = self
            .formats
            .get(self.selected_format)
            .map(|f| f.label())
            .unwrap_or_default();
        let effect_idx = self.effect as i32;
        let dz = self.digital_zoom;
        let mut props: Vec<(String, PropertyState)> = Vec::new();
        for row in &self.rows {
            props.push((
                row.info.id.key().to_string(),
                PropertyState { value: row.info.value, auto: row.auto },
            ));
        }
        let profile = settings::get_profile(&mut self.settings, &key);
        profile.format_label = fmt_label;
        profile.digital_zoom_percent = dz;
        profile.effect = effect_idx;
        profile.properties.clear();
        for (k, v) in props {
            profile.properties.insert(k, v);
        }
        settings::save_settings(&self.settings);
    }

    fn apply_saved_profile(&mut self) {
        let key = self.current_key();
        if key.is_empty() {
            return;
        }
        let Some(bound) = &self.bound else { return };
        let filter = bound.filter.clone();
        let Some(profile) = self.settings.cameras.get(&key).cloned() else {
            return;
        };
        self.digital_zoom = if profile.digital_zoom_percent < 100 {
            100
        } else {
            profile.digital_zoom_percent
        };
        self.effect = Effect::from_index(profile.effect);
        slider_set_pos(self.dzoom_slider, self.digital_zoom);
        set_combo_sel(self.effect_combo, self.effect as i32);
        for row in &mut self.rows {
            if let Some(st) = profile.properties.get(row.info.id.key()) {
                let v = st.value.clamp(row.info.min, row.info.max);
                if set_property(&filter, row.info.id, v, st.auto) {
                    row.info.value = v;
                    row.info.flags = if st.auto {
                        PropId::FLAG_AUTO
                    } else {
                        PropId::FLAG_MANUAL
                    };
                    slider_set_pos(row.slider, v);
                    row.auto = st.auto;
                    invalidate_hwnd(row.auto_toggle);
                }
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(self.props_hwnd), None, false);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
        if !profile.format_label.is_empty() {
            if let Some(idx) = self.formats.iter().position(|f| f.label() == profile.format_label) {
                self.selected_format = idx;
                set_combo_sel(self.format_combo, idx as i32);
            }
        }
    }

    /// (Re)build the property rows inside the scrolling panel, grouped:
    /// Zoom card (hardware) first, then Camera, then Image sections.
    fn refresh_rows(&mut self, props: Vec<PropertyInfo>) {
        for row in self.rows.drain(..) {
            unsafe {
                let _ = DestroyWindow(row.slider);
                let _ = DestroyWindow(row.auto_toggle);
            }
        }
        self.section_headers.clear();
        self.properties = props;
        self.props_scroll = 0;
        if self.properties.is_empty() {
            self.props_content_h = 0;
            self.update_props_scrollbar();
            self.set_status(
                "This device exposes no hardware controls (virtual camera?). Preview still works.",
            );
            return;
        }

        let rail_w = self.sc(400);
        let mut y = self.sc(4);

        // Order: Zoom first (own card), then the rest grouped.
        let mut ordered: Vec<PropertyInfo> = Vec::new();
        let mut rest: Vec<PropertyInfo> = Vec::new();
        for p in self.properties.iter() {
            if matches!(p.id, PropId::Cam(CamCtrl::Zoom)) {
                ordered.push(p.clone());
            } else {
                rest.push(p.clone());
            }
        }
        // Camera section, then Image section.
        let cam: Vec<&PropertyInfo> = rest.iter().filter(|p| matches!(p.id, PropId::Cam(_))).collect();
        let img: Vec<&PropertyInfo> = rest.iter().filter(|p| matches!(p.id, PropId::Vid(_))).collect();

        // No hardware Zoom on this camera (driver doesn't expose
        // CameraControl_Zoom): say so explicitly instead of the Zoom row
        // silently missing — Digital zoom below is the fallback.
        if ordered.is_empty() {
            self.section_headers.push((
                y,
                "ZOOM: NOT SUPPORTED BY THIS CAMERA — USE DIGITAL ZOOM BELOW".to_string(),
            ));
            y += self.sc(24);
        }

        let mut idx = 0usize;
        for p in &ordered {
            let h = self.sc(58);
            let (slider, auto_toggle) = unsafe {
                make_prop_row(self.props_hwnd, IDC_PROP_BASE + idx as i32, y, rail_w, p)
            };
            self.rows.push(PropRow {
                info: p.clone(),
                slider,
                auto_toggle,
                auto: p.flags & PropId::FLAG_AUTO != 0,
                y,
                height: h,
                emphasize: true,
            });
            idx += 1;
            y += h + self.sc(8);
        }
        if !cam.is_empty() {
            y += self.sc(6);
            // Section header is drawn by props_proc WM_PAINT (no STATIC).
            self.section_headers.push((y, "CAMERA".to_string()));
            y += self.sc(24);
            for p in cam {
                let h = self.sc(52);
                let (slider, auto_toggle) = unsafe {
                    make_prop_row(self.props_hwnd, IDC_PROP_BASE + idx as i32, y, rail_w, p)
                };
                self.rows.push(PropRow {
                    info: (*p).clone(),
                    slider,
                    auto_toggle,
                    auto: p.flags & PropId::FLAG_AUTO != 0,
                    y,
                    height: h,
                    emphasize: false,
                });
                idx += 1;
                y += h + self.sc(6);
            }
        }
        if !img.is_empty() {
            y += self.sc(6);
            self.section_headers.push((y, "IMAGE".to_string()));
            y += self.sc(24);
            for p in img {
                let h = self.sc(52);
                let (slider, auto_toggle) = unsafe {
                    make_prop_row(self.props_hwnd, IDC_PROP_BASE + idx as i32, y, rail_w, p)
                };
                self.rows.push(PropRow {
                    info: (*p).clone(),
                    slider,
                    auto_toggle,
                    auto: p.flags & PropId::FLAG_AUTO != 0,
                    y,
                    height: h,
                    emphasize: false,
                });
                idx += 1;
                y += h + self.sc(6);
            }
        }
        self.props_content_h = y + self.sc(8);
        self.update_props_scrollbar();
        self.layout_props_rows();
        self.set_status(&format!("{} controls available.", self.rows.len()));
    }

    fn layout_props_rows(&mut self) {
        // Scroll-follows-focus: if the focused window is a row slider that
        // is currently off-panel, nudge props_scroll so the row is visible.
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.props_hwnd, &mut rc);
        }
        let ph = rc.bottom - rc.top;
        if ph > 0 {
            let focused = unsafe { GetFocus() };
            let hit = self
                .rows
                .iter()
                .find(|r| r.slider.0 == focused.0 || r.auto_toggle.0 == focused.0);
            if let Some(row) = hit {
                let top = row.y - self.props_scroll;
                if top < 0 {
                    self.props_scroll = row.y;
                } else if top + row.height > ph {
                    self.props_scroll = row.y + row.height - ph;
                }
                let max_scroll = (self.props_content_h - ph).max(0);
                self.props_scroll = self.props_scroll.clamp(0, max_scroll);
                self.update_props_scrollbar();
            }
        }
        // Rows are positioned at (contentY - scroll); hide those off-panel.
        // Labels/values are drawn in props WM_PAINT, so only the slider and
        // the pill toggle are children that need moving.
        let rail_w = self.sc(400);
        let pad = self.sc(12);
        let slider_w = rail_w - pad * 2 - self.sc(118);
        for row in &self.rows {
            let top = row.y - self.props_scroll;
            let visible = top + row.height > 0 && top < ph;
            for h in [row.slider, row.auto_toggle] {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                        h,
                        if visible { SW_SHOW } else { windows::Win32::UI::WindowsAndMessaging::SW_HIDE },
                    );
                }
            }
            if visible {
                let slider_y = top + self.sc(18);
                move_child(row.slider, pad, slider_y, slider_w.max(self.sc(80)), self.sc(26));
                move_child(
                    row.auto_toggle,
                    rail_w - pad - self.sc(74),
                    slider_y + self.sc(2),
                    self.sc(74),
                    self.sc(26),
                );
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(self.props_hwnd), None, false);
        }
    }

    fn update_props_scrollbar(&self) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.props_hwnd, &mut rc);
        }
        let ph = (rc.bottom - rc.top).max(1) as i32;
        let max_scroll = (self.props_content_h - ph).max(0);
        let mut si = SCROLLINFO::default();
        si.cbSize = std::mem::size_of::<SCROLLINFO>() as u32;
        si.fMask = SIF_RANGE | SIF_PAGE | SIF_POS;
        si.nMin = 0;
        si.nMax = self.props_content_h;
        si.nPage = ph as u32;
        si.nPos = self.props_scroll.min(max_scroll);
        unsafe {
            let _ = windows::Win32::UI::Controls::SetScrollInfo(
                self.props_hwnd,
                SCROLLBAR_CONSTANTS(1),
                &si,
                true,
            );
        }
        let _ = max_scroll;
    }

    fn load_selected_device(&mut self, index: usize) {
        self.stop_graph();
        self.bound = None;
        if index >= self.devices.len() {
            self.refresh_rows(Vec::new());
            self.set_status("No camera selected.");
            return;
        }
        // Stage logging: on a machine with a real camera this pins down
        // exactly which driver call kills the app, if any (crash.log).
        crate::log_crash(&format!("load_selected_device[{index}]: bind"));
        match bind_device(index) {
            Ok(bound) => {
                let filter = bound.filter.clone();
                crate::log_crash("load_selected_device: read_properties");
                let props = directshow::read_properties(&filter);
                crate::log_crash(&format!(
                    "load_selected_device: read_formats ({} props so far)",
                    props.len()
                ));
                let formats = directshow::read_formats(&filter);
                crate::log_crash(&format!(
                    "load_selected_device: {} props, {} formats; building rows",
                    props.len(),
                    formats.len()
                ));
                self.formats = formats;
                self.selected_format = 0;
                self.bound = Some(bound);
                // Resolve the saved format BEFORE start_graph below.
                // apply_saved_profile only updates selected_format, so it
                // must run before the graph is built or startup always uses
                // formats[0] (observed: saved 1920x1080, graph negotiated
                // 640x480). Also apply IAMStreamConfig for the saved format
                // while the graph is stopped so the driver opens at the
                // requested resolution instead of its default.
                if let Some(saved_label) = self
                    .settings
                    .cameras
                    .get(&self.current_key())
                    .map(|p| p.format_label.clone())
                    .filter(|s| !s.is_empty())
                {
                    if let Some(idx) = self
                        .formats
                        .iter()
                        .position(|f| f.label() == saved_label)
                    {
                        self.selected_format = idx;
                    }
                }
                if let Some(fmt) = self.formats.get(self.selected_format).cloned() {
                    crate::log_crash(&format!(
                        "load_selected_device: applying format {} via IAMStreamConfig",
                        fmt.label()
                    ));
                    let _ = directshow::set_format(&filter, &fmt);
                }
                self.refresh_rows(props);
                crate::log_crash("load_selected_device: rows built; populating combos");
                self.populate_format_combo();
                self.apply_saved_profile();
                self.refresh_preset_combo();
                crate::log_crash("load_selected_device: starting graph");
                self.start_graph();
                crate::log_crash("load_selected_device: done");
            }
            Err(_e) => {
                self.set_status(
                    "Couldn't open that camera. It may be in use elsewhere — close other camera apps and press Refresh.",
                );
                self.refresh_rows(Vec::new());
            }
        }
    }

    fn populate_format_combo(&mut self) {
        send(self.format_combo, CB_RESETCONTENT, 0, 0);
        for f in &self.formats {
            let wide: Vec<u16> = f.label().encode_utf16().chain(std::iter::once(0)).collect();
            send(self.format_combo, CB_ADDSTRING, 0, wide.as_ptr() as isize);
        }
        set_combo_sel(self.format_combo, self.selected_format as i32);
    }

    fn start_graph(&mut self) {
        if self.graph.is_some() {
            return;
        }
        let Some(bound) = &self.bound else { return };
        // Clone the filter handle + name so the immutable borrow of
        // self.bound ends before the &mut self re-apply below.
        let filter = bound.filter.clone();
        let cam_name = bound.friendly_name.clone();
        // Apply the selected format to the driver while stopped, on EVERY
        // start (not just device load): after a format-combo change the
        // handler stops the graph then calls us, and SetFormat must land
        // before build connects — otherwise the driver opens at its default
        // (observed: requested 1920x1080, negotiated 640x480).
        if let Some(fmt) = self.formats.get(self.selected_format).cloned() {
            let applied = directshow::set_format(&filter, &fmt);
            crate::log_crash(&format!(
                "start_graph: set_format {} -> {}",
                fmt.label(),
                applied
            ));
        }
        let (w, h) = self
            .formats
            .get(self.selected_format)
            .map(|f| (f.width, f.height))
            .unwrap_or((640, 480));
        match CaptureGraph::build(&filter, w, h) {
            Ok(graph) => {
                self.graph = Some(graph);
                let run_res = match self.graph.as_ref() {
                    Some(g) => g.run(),
                    None => Err("graph missing after build".to_string()),
                };
                match run_res {
                    Ok(()) => {
                        self.running = true;
                        // Re-apply saved hardware values AFTER the graph
                        // starts running: UVC drivers reset controls to
                        // defaults on stream start, which silently undid
                        // the pre-start apply in load_selected_device
                        // ("controls work but nothing persists").
                        self.apply_saved_profile();
                        let g = match self.graph.as_ref() {
                            Some(g) => g,
                            None => return,
                        };
                        if (g.video_width, g.video_height) != (w, h) {
                            self.set_status(&format!(
                                "Preview running — {}×{} {} (camera negotiated {}×{}; requested {}×{}).",
                                g.video_width,
                                g.video_height,
                                cam_name,
                                g.video_width,
                                g.video_height,
                                w,
                                h
                            ));
                        } else {
                            self.set_status(&format!(
                                "Preview running — {}×{} {}.",
                                g.video_width,
                                g.video_height,
                                cam_name
                            ));
                        }
                        set_text(self.startstop_btn, "Stop preview");
                        unsafe {
                            let _ = EnableWindow(self.startstop_btn, true);
                            let _ = EnableWindow(self.device_combo, false);
                        }
                        self.invalidate_preview();
                    }
                    Err(_e) => {
                        self.graph = None;
                        self.set_status(
                            "Couldn't start the preview. Another app may be using this camera — close it, then press Start preview again.",
                        );
                    }
                }
            }
            Err(_e) => {
                self.set_status(
                    "Couldn't start the preview. This camera may be in use by another app — close it there and press Start preview again.",
                );
            }
        }
    }

    fn stop_graph(&mut self) {
        if let Some(g) = self.graph.take() {
            g.stop();
            drop(g);
        }
        self.running = false;
        self.last_frame_count = 0;
        set_text(self.startstop_btn, "Start preview");
        unsafe {
            let _ = EnableWindow(self.device_combo, true);
        }
        self.invalidate_preview();
    }

    fn invalidate_preview(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.preview_hwnd), None, false);
        }
    }

    fn apply_digital_zoom(&mut self) {
        // Only the digital-zoom row needs repainting (its drawn value text).
        // Invalidating the whole main window on every drag tick repaints the
        // header gradient + cards each time — that's the flicker. Compute
        // the row rect from the slider's current position (client coords).
        unsafe {
            let mut sr = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(self.dzoom_slider, &mut sr);
            let mut wr = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(self.hwnd, &mut wr);
            let rect = RECT {
                left: sr.left - wr.left - self.sc(140),
                top: sr.top - wr.top - self.sc(22),
                right: sr.left - wr.left + self.sc(430),
                bottom: sr.top - wr.top + self.sc(30),
            };
            let _ = InvalidateRect(Some(self.hwnd), Some(&rect), false);
        }
        self.invalidate_preview();
    }

    fn tick_preview(&mut self) {
        if !self.running {
            return;
        }
        let Some(g) = &self.graph else { return };
        let count = g.state.frames_received.load(Ordering::Relaxed);
        if count != self.last_frame_count {
            self.last_frame_count = count;
            self.invalidate_preview();
        }
    }

    fn reset_defaults(&mut self) {
        let Some(bound) = &self.bound else { return };
        let filter = bound.filter.clone();
        for row in &mut self.rows {
            let auto = row.auto;
            if set_property(&filter, row.info.id, row.info.default, auto) {
                row.info.value = row.info.default;
                slider_set_pos(row.slider, row.info.default);
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(self.props_hwnd), None, false);
        }
        self.set_status("Defaults restored.");
        self.save_profile();
    }

    fn current_snapshot(&self) -> crate::models::PresetData {
        let mut props = std::collections::HashMap::new();
        for row in &self.rows {
            props.insert(
                row.info.id.key().to_string(),
                PropertyState { value: row.info.value, auto: row.auto },
            );
        }
        crate::models::PresetData {
            properties: props,
            format_label: self
                .formats
                .get(self.selected_format)
                .map(|f| f.label())
                .unwrap_or_default(),
            digital_zoom_percent: self.digital_zoom,
            effect: self.effect as i32,
        }
    }

    fn refresh_preset_combo(&mut self) {
        let key = self.current_key();
        send(self.preset_combo, CB_RESETCONTENT, 0, 0);
        if let Some(cam) = self.settings.cameras.get(&key) {
            let mut names: Vec<&String> = cam.presets.keys().collect();
            names.sort();
            for n in names {
                let wide: Vec<u16> = n.encode_utf16().chain(std::iter::once(0)).collect();
                send(self.preset_combo, CB_ADDSTRING, 0, wide.as_ptr() as isize);
            }
        }
        set_combo_sel(self.preset_combo, -1);
    }

    fn save_named_preset(&mut self, name: &str) {
        let key = self.current_key();
        if key.is_empty() || name.trim().is_empty() {
            self.set_status("Select a camera first, then name your preset.");
            return;
        }
        let snap = self.current_snapshot();
        let profile = settings::get_profile(&mut self.settings, &key);
        profile.presets.insert(name.trim().to_string(), snap);
        settings::save_settings(&self.settings);
        self.refresh_preset_combo();
        self.set_status(&format!("Preset \"{}\" saved for this camera.", name.trim()));
    }

    fn apply_preset(&mut self, name: &str) {
        let key = self.current_key();
        let Some(bound) = &self.bound else { return };
        let filter = bound.filter.clone();
        let Some(preset) = self
            .settings
            .cameras
            .get(&key)
            .and_then(|c| c.presets.get(name))
            .cloned()
        else {
            return;
        };
        self.digital_zoom = if preset.digital_zoom_percent < 100 {
            100
        } else {
            preset.digital_zoom_percent
        };
        self.effect = Effect::from_index(preset.effect);
        slider_set_pos(self.dzoom_slider, self.digital_zoom);
        set_combo_sel(self.effect_combo, self.effect as i32);
        for row in &mut self.rows {
            if let Some(st) = preset.properties.get(row.info.id.key()) {
                let v = st.value.clamp(row.info.min, row.info.max);
                if set_property(&filter, row.info.id, v, st.auto) {
                    row.info.value = v;
                    row.info.flags = if st.auto { PropId::FLAG_AUTO } else { PropId::FLAG_MANUAL };
                    slider_set_pos(row.slider, v);
                    row.auto = st.auto;
                    invalidate_hwnd(row.auto_toggle);
                }
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(self.props_hwnd), None, false);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
        if !preset.format_label.is_empty() {
            if let Some(idx) = self.formats.iter().position(|f| f.label() == preset.format_label) {
                self.selected_format = idx;
                set_combo_sel(self.format_combo, idx as i32);
            }
        }
        self.invalidate_preview();
        self.set_status(&format!("Preset \"{}\" applied.", name));
    }

    fn delete_named_preset(&mut self, name: &str) {
        let key = self.current_key();
        if let Some(cam) = self.settings.cameras.get_mut(&key) {
            cam.presets.remove(name);
        }
        settings::save_settings(&self.settings);
        self.refresh_preset_combo();
        self.set_status(&format!("Preset \"{}\" deleted.", name));
    }

    fn snapshot(&mut self) {
        let Some(g) = &self.graph else {
            self.set_status("Start the preview first, then take a snapshot.");
            return;
        };
        let frame = {
            let lock = g.state.frames.lock().ok();
            lock.and_then(|slot| slot.clone())
        };
        match frame {
            Some(mut f) => {
                apply_effect(&mut f, self.effect);
                let path = "GoofyCam-snapshot.bmp";
                match write_bmp(path, &f) {
                    Ok(()) => self.set_status(&format!(
                        "Snapshot saved — {}×{} ({}).",
                        f.width,
                        f.height,
                        path
                    )),
                    Err(_e) => self.set_status(
                        "Couldn't save the snapshot. Close any app holding GoofyCam-snapshot.bmp, then try again.",
                    ),
                }
            }
            None => self.set_status("No frame yet — give the camera a moment."),
        }
    }
}

fn write_bmp(path: &str, f: &Frame) -> std::io::Result<()> {
    use std::io::Write;
    let w = f.width.max(1) as u32;
    let h = f.height.max(1) as u32;
    let row = ((w * 3 + 3) & !3) as usize;
    let img = (row as u32 * h) as usize;
    let mut buf: Vec<u8> = Vec::with_capacity(54 + img);
    buf.extend_from_slice(b"BM");
    buf.extend_from_slice(&((54 + img) as u32).to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&54u32.to_le_bytes());
    buf.extend_from_slice(&40u32.to_le_bytes());
    buf.extend_from_slice(&(w as i32).to_le_bytes());
    buf.extend_from_slice(&(h as i32).to_le_bytes()); // top-down
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&24u16.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&(img as u32).to_le_bytes());
    buf.extend_from_slice(&2835i32.to_le_bytes());
    buf.extend_from_slice(&2835i32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    // Frame.rgb is top-down RGB; BMP wants BGR rows (bottom-up for +h, but we
    // wrote negative height via signed i32 above? h as i32 positive = bottom-up).
    // We stored positive h, so emit rows bottom-first BGR.
    for y in (0..h as usize).rev() {
        if let Some(r) = f.rgb.get(y * w as usize * 3..(y + 1) * w as usize * 3) {
            for px in r.chunks_exact(3) {
                buf.push(px[2]);
                buf.push(px[1]);
                buf.push(px[0]);
            }
        }
        for _ in (w as usize * 3)..row {
            buf.push(0);
        }
    }
    let mut file = std::fs::File::create(path)?;
    file.write_all(&buf)
}

// --- Win32 helpers ---------------------------------------------------------

unsafe fn make_control(
    parent: HWND,
    class: &str,
    text: &str,
    style: WINDOW_STYLE,
    id: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> HWND {
    let class_w: Vec<u16> = class.encode_utf16().chain(std::iter::once(0)).collect();
    let text_w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let id_ptr = id as *mut c_void;
    CreateWindowExW(
        WINDOW_EX_STYLE(0),
        PCWSTR(class_w.as_ptr()),
        PCWSTR(text_w.as_ptr()),
        style,
        x,
        y,
        w,
        h,
        Some(parent),
        Some(windows::Win32::UI::WindowsAndMessaging::HMENU(id_ptr)),
        None,
        None,
    )
    .unwrap_or_default()
}

fn invalidate_hwnd(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Letterspace a section label ("CAMERA" -> "C A M E R A") so the drawn
/// labels read like modern eyebrow text without needing font APIs.
fn spaced_label(text: &str) -> String {
    text.chars().map(|c| c.to_string()).collect::<Vec<_>>().join("\u{2009}")
}

unsafe fn send_font(hwnd: HWND, font: &HFONT) {
    // WM_SETFONT = 0x30
    send(hwnd, 0x30, font.0 as usize, 1);
}

unsafe fn make_property_slider(
    parent: HWND,
    id: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    min: i32,
    max: i32,
    step: i32,
    value: i32,
    default: i32,
) -> HWND {
    let hwnd = make_control(
        parent,
        "GoofyCamSlider",
        "",
        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0),
        id,
        x,
        y,
        w,
        h,
    );
    if hwnd.0.is_null() {
        return hwnd;
    }
    let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
    let boxed = Box::into_raw(Box::new(SliderData {
        min: lo,
        max: hi,
        step: step.max(1),
        value: value.clamp(lo, hi),
        default: default.clamp(lo, hi),
        hot: false,
        pressed: false,
        focused: false,
    }));
    let prev = SetWindowLongPtrW(hwnd, GWLP_USERDATA, boxed as isize);
    if prev != 0 {
        // Defensive: a previous allocation should not exist for a fresh
        // window, but never leak/overwrite one blindly (and never
        // double-free it later via WM_DESTROY).
        let _ = Box::from_raw(prev as *mut SliderData);
    }
    hwnd
}

unsafe fn make_prop_row(
    parent: HWND,
    id: i32,
    y: i32,
    rail_w: i32,
    p: &PropertyInfo,
) -> (HWND, HWND) {
    let dpi = STATE.as_ref().map(|s| s.dpi).unwrap_or(96);
    let sc = |v: i32| (v * dpi as i32 / 96).max(1);
    let pad = sc(12);
    let slider_w = rail_w - pad * 2 - sc(118);
    let slider_y = y + sc(18);

    let slider = make_property_slider(
        parent,
        id,
        pad,
        slider_y,
        slider_w.max(sc(80)),
        sc(26),
        p.min,
        p.max,
        p.step,
        p.value,
        p.default,
    );

    let auto_toggle = make_control(
        parent,
        "BUTTON",
        "Auto",
        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW),
        id + 20000,
        rail_w - pad - sc(74),
        slider_y + sc(2),
        sc(74),
        sc(22),
    );
    if let Some(st) = STATE.as_ref() {
        send_font(auto_toggle, &st.fonts.small);
    }
    let _ = windows::Win32::UI::Controls::SetWindowTheme(
        auto_toggle,
        PCWSTR::null(),
        PCWSTR::null(),
    );
    // If the driver reports manual-only (caps has no Auto bit), lock the toggle.
    if p.caps_flags & PropId::FLAG_AUTO == 0 {
        let _ = EnableWindow(auto_toggle, false);
    }
    (slider, auto_toggle)
}

unsafe fn slider_data(hwnd: HWND) -> *mut SliderData {
    GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SliderData
}

fn slider_set_pos(hwnd: HWND, v: i32) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let d = slider_data(hwnd);
        if !d.is_null() {
            let (lo, hi) = if (*d).min <= (*d).max {
                ((*d).min, (*d).max)
            } else {
                ((*d).max, (*d).min)
            };
            (*d).value = v.clamp(lo, hi);
        }
    }
    invalidate_hwnd(hwnd);
}

fn slider_get_pos(hwnd: HWND) -> i32 {
    unsafe {
        let d = slider_data(hwnd);
        if d.is_null() { 0 } else { (*d).value }
    }
}

fn slider_notify(hwnd: HWND, code: i32) {
    unsafe {
        let parent = GetParent(hwnd).unwrap_or_default();
        if parent.0.is_null() {
            return;
        }
        let wp = (code as usize & 0xFFFF) | (0 << 16);
        let _ = send(parent, WM_HSCROLL, wp, hwnd.0 as isize);
    }
}

fn slider_apply(hwnd: HWND, new_value: i32, code: i32) {
    unsafe {
        let d = slider_data(hwnd);
        if d.is_null() {
            return;
        }
        let snapped = {
            let lo = (*d).min;
            let hi = (*d).max;
            let step = (*d).step.max(1);
            let mut v = new_value.clamp(lo, hi);
            if step > 1 {
                v = lo + ((v - lo + step / 2) / step) * step;
                v = v.clamp(lo, hi);
            }
            v
        };
        if snapped != (*d).value {
            (*d).value = snapped;
            invalidate_hwnd(hwnd);
        }
        slider_notify(hwnd, code);
    }
}

fn slider_lerp(a: (u8, u8, u8), b: (u8, u8, u8), t: f64) -> (u8, u8, u8) {
    let mix = |x: u8, y: u8| -> u8 {
        (x as f64 + (y as f64 - x as f64) * t).round().clamp(0.0, 255.0) as u8
    };
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

extern "system" fn slider_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => LRESULT(0),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if hdc.is_invalid() {
                    return LRESULT(0);
                }
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                // Double-buffered paint: compose into a memory DC, then blit
                // once. Painting straight to the screen during a drag flashes
                // the erase+redraw (visible flicker).
                let mem = windows::Win32::Graphics::Gdi::CreateCompatibleDC(Some(hdc));
                if mem.is_invalid() {
                    let _ = EndPaint(hwnd, &ps);
                    return LRESULT(0);
                }
                let bmp = windows::Win32::Graphics::Gdi::CreateCompatibleBitmap(
                    hdc,
                    (rc.right - rc.left).max(1),
                    (rc.bottom - rc.top).max(1),
                );
                let old_bmp = SelectObject(mem, HGDIOBJ(bmp.0));
                let hdc = mem;
                // Transparent over the card: wash the whole client area with
                // the card colour first (parent already paints card colour).
                fill_rect_color(hdc, &rc, C_CARD);
                let d = slider_data(hwnd);
                if !d.is_null() {
                    let min = (*d).min;
                    let max = (*d).max;
                    let value = (*d).value;
                    let hot = (*d).hot;
                    let pressed = (*d).pressed;
                    let focused = (*d).focused;
                    let dpi = STATE.as_ref().map(|s| s.dpi).unwrap_or(96);
                    let sc = |v: i32| (v * dpi as i32 / 96).max(1);
                    let track_h = sc(5).max(3);
                    let cy = (rc.top + rc.bottom) / 2;
                    let thumb_r_base = if pressed {
                        sc(9)
                    } else if hot {
                        sc(8)
                    } else {
                        sc(7)
                    };
                    let track_left = sc(8);
                    let track_right = (rc.right - sc(8)).max(track_left + 1);
                    let track_top = cy - track_h / 2;
                    let track_bottom = track_top + track_h;
                    let frac = if max > min {
                        (value - min) as f64 / (max - min) as f64
                    } else {
                        0.0
                    };
                    let thumb_cx =
                        track_left + ((track_right - track_left) as f64 * frac).round() as i32;
                    // track (unfilled)
                    let track_rc = RECT {
                        left: track_left,
                        top: track_top,
                        right: track_right,
                        bottom: track_bottom,
                    };
                    rounded_card(hdc, &track_rc, C_TRACK, C_TRACK, track_h);
                    // filled portion
                    if thumb_cx > track_left {
                        let fill_rc = RECT {
                            left: track_left,
                            top: track_top,
                            right: thumb_cx,
                            bottom: track_bottom,
                        };
                        rounded_card(hdc, &fill_rc, C_ACCENT, C_ACCENT, track_h);
                    }
                    // thumb
                    let r = thumb_r_base;
                    let thumb = RECT {
                        left: thumb_cx - r,
                        top: cy - r,
                        right: thumb_cx + r,
                        bottom: cy + r,
                    };
                    let thumb_fill = if pressed {
                        (200, 245, 238)
                    } else if hot {
                        (235, 252, 248)
                    } else {
                        (220, 232, 240)
                    };
                    rounded_card(hdc, &thumb, thumb_fill, C_BORDER, r * 2);
                    // inner highlight (small offset ellipse, top-left)
                    let hl = RECT {
                        left: thumb.left + r / 3,
                        top: thumb.top + r / 4,
                        right: thumb.right - r / 3,
                        bottom: thumb.top + (r * 5) / 4,
                    };
                    let hl_brush = CreateSolidBrush(crgb((255, 255, 255)));
                    let old_b = SelectObject(hdc, HGDIOBJ(hl_brush.0));
                    let null_pen = GetStockObject(windows::Win32::Graphics::Gdi::GET_STOCK_OBJECT_FLAGS(NULL_BRUSH.0 as i32));
                    let old_p = SelectObject(hdc, null_pen);
                    let _ = Ellipse(hdc, hl.left, hl.top, hl.right, hl.bottom);
                    let _ = SelectObject(hdc, old_p);
                    let _ = SelectObject(hdc, old_b);
                    let _ = DeleteObject(HGDIOBJ(hl_brush.0));
                    if focused {
                        let fr = RECT {
                            left: thumb.left - 3,
                            top: thumb.top - 3,
                            right: thumb.right + 3,
                            bottom: thumb.bottom + 3,
                        };
                        let _ = DrawFocusRect(hdc, &fr);
                    }
                }
                // Blit the composed frame in one go, then clean up.
                let _ = windows::Win32::Graphics::Gdi::BitBlt(
                    ps.hdc,
                    rc.left,
                    rc.top,
                    rc.right - rc.left,
                    rc.bottom - rc.top,
                    Some(mem),
                    rc.left,
                    rc.top,
                    SRCCOPY,
                );
                let _ = SelectObject(mem, old_bmp);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = windows::Win32::Graphics::Gdi::DeleteDC(mem);
                let _ = EndPaint(hwnd, &mut ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEMOVE => {
                let d = slider_data(hwnd);
                if d.is_null() {
                    return LRESULT(0);
                }
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let inside = x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom;
                if (*d).pressed {
                    let dpi = STATE.as_ref().map(|s| s.dpi).unwrap_or(96);
                    let sc = |v: i32| (v * dpi as i32 / 96).max(1);
                    let track_left = sc(8);
                    let track_right = (rc.right - sc(8)).max(track_left + 1);
                    let frac = ((x - track_left) as f64 / (track_right - track_left).max(1) as f64)
                        .clamp(0.0, 1.0);
                    let v = (*d).min
                        + ((frac * ((*d).max - (*d).min) as f64).round() as i32);
                    slider_apply(hwnd, v, SCROLL_CMD_THUMBTRACK);
                } else if inside != (*d).hot {
                    (*d).hot = inside;
                    invalidate_hwnd(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let d = slider_data(hwnd);
                if !d.is_null() {
                    (*d).pressed = true;
                    (*d).hot = true;
                    let _ = SetCapture(hwnd);
                    let _ = SetFocus(Some(hwnd));
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let dpi = STATE.as_ref().map(|s| s.dpi).unwrap_or(96);
                    let sc = |v: i32| (v * dpi as i32 / 96).max(1);
                    let track_left = sc(8);
                    let track_right = (rc.right - sc(8)).max(track_left + 1);
                    let frac = ((x - track_left) as f64 / (track_right - track_left).max(1) as f64)
                        .clamp(0.0, 1.0);
                    let v = (*d).min
                        + ((frac * ((*d).max - (*d).min) as f64).round() as i32);
                    slider_apply(hwnd, v, SCROLL_CMD_THUMBTRACK);
                    invalidate_hwnd(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let d = slider_data(hwnd);
                if !d.is_null() && (*d).pressed {
                    (*d).pressed = false;
                    let _ = ReleaseCapture();
                    slider_notify(hwnd, SCROLL_CMD_ENDSCROLL);
                    invalidate_hwnd(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let d = slider_data(hwnd);
                if !d.is_null() {
                    slider_apply(hwnd, (*d).default, SCROLL_CMD_THUMBTRACK);
                    slider_notify(hwnd, SCROLL_CMD_ENDSCROLL);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let d = slider_data(hwnd);
                if d.is_null() {
                    return LRESULT(0);
                }
                let vk = wparam.0 as i32;
                let cur = (*d).value;
                let step = (*d).step.max(1);
                let page = step * 10;
                let (newv, code) = match vk {
                    x if x == VK_LEFT || x == VK_DOWN => (cur - step, SCROLL_CMD_LINEUP),
                    x if x == VK_RIGHT || x == VK_UP => (cur + step, SCROLL_CMD_LINEDOWN),
                    x if x == VK_PRIOR => (cur - page, SCROLL_CMD_PAGEUP),
                    x if x == VK_NEXT => (cur + page, SCROLL_CMD_PAGEDOWN),
                    x if x == VK_HOME => ((*d).min, SCROLL_CMD_TOP),
                    x if x == VK_END => ((*d).max, SCROLL_CMD_BOTTOM),
                    _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
                };
                slider_apply(hwnd, newv, code);
                LRESULT(0)
            }
            WM_SETFOCUS => {
                let d = slider_data(hwnd);
                if !d.is_null() {
                    (*d).focused = true;
                    invalidate_hwnd(hwnd);
                }
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                let d = slider_data(hwnd);
                if !d.is_null() {
                    (*d).focused = false;
                    (*d).hot = false;
                    invalidate_hwnd(hwnd);
                }
                LRESULT(0)
            }
            WM_GETDLGCODE => LRESULT(0x0001), // DLGC_WANTALLKEYS-ish (arrows)
            WM_DESTROY => {
                let d = slider_data(hwnd);
                if !d.is_null() {
                    let _ = Box::from_raw(d);
                    let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn move_child(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        let flags = windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
            windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER.0
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE.0,
        );
        let _ = if w > 0 && h > 0 {
            SetWindowPos(hwnd, None, x, y, w, h, flags)
        } else {
            SetWindowPos(
                hwnd,
                None,
                x,
                y,
                0,
                0,
                flags | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
            )
        };
    }
}

/// Format a live numeric readout with tabular-width digits (better-typography:
/// tabular-nums on changing values, so readouts don't jitter horizontally).
/// Negative values keep their sign; width is padded so the column stays put.
fn format_value(v: i32) -> String {
    if v < 0 {
        format!("-{:<5}", v.unsigned_abs())
    } else {
        format!("{:<6}", v)
    }
}

fn set_text(hwnd: HWND, text: &str) {
    let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    }
}
fn set_combo_sel(hwnd: HWND, idx: i32) {
    send(hwnd, CB_SETCURSEL, idx as usize, 0);
}
fn get_combo_sel(hwnd: HWND) -> i32 {
    send(hwnd, CB_GETCURSEL, 0, 0).0 as i32
}

const CB_GETLBTEXTLEN: u32 = 0x149;
const CB_GETLBTEXT: u32 = 0x148;
const WM_GETTEXT: u32 = 0x000D;
const WM_GETTEXTLENGTH: u32 = 0x000E;

fn combo_item_text(hwnd: HWND, idx: i32) -> String {
    let len = send(hwnd, CB_GETLBTEXTLEN, idx as usize, 0).0.max(0) as usize;
    if len == 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len + 1];
    send(hwnd, CB_GETLBTEXT, idx as usize, buf.as_mut_ptr() as isize);
    String::from_utf16_lossy(&buf[..len])
}
// --- drawing helpers -------------------------------------------------------

unsafe fn fill_rect_color(hdc: HDC, rc: &RECT, c: (u8, u8, u8)) {
    let brush = CreateSolidBrush(crgb(c));
    FillRect(hdc, rc, HBRUSH(brush.0));
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn rounded_card(hdc: HDC, rc: &RECT, fill: (u8, u8, u8), border: (u8, u8, u8), radius: i32) {
    let brush = CreateSolidBrush(crgb(fill));
    let pen = CreatePen(PS_SOLID, 1, gdi_rgb(border));
    let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
    let _ = SelectObject(hdc, old_b);
    let _ = SelectObject(hdc, old_p);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

/// Fill-only rounded rect (NULL_PEN) — separation comes from the fill step
/// vs the surface behind it, never from an outline.
unsafe fn rounded_fill(hdc: HDC, rc: &RECT, fill: (u8, u8, u8), radius: i32) {
    let brush = CreateSolidBrush(crgb(fill));
    let pen = GetStockObject(windows::Win32::Graphics::Gdi::GET_STOCK_OBJECT_FLAGS(
        windows::Win32::Graphics::Gdi::NULL_PEN.0 as i32,
    ));
    let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_p = SelectObject(hdc, pen);
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
    let _ = SelectObject(hdc, old_b);
    let _ = SelectObject(hdc, old_p);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

/// 2px solid accent outline, inset — drawn only for transient keyboard
/// focus (ODS_FOCUS) on owner-drawn buttons.
unsafe fn focus_outline(hdc: HDC, rc: &RECT, inset: i32, radius: i32) {
    let pen = CreatePen(PS_SOLID, 2, crgb(C_ACCENT));
    let brush = GetStockObject(windows::Win32::Graphics::Gdi::GET_STOCK_OBJECT_FLAGS(NULL_BRUSH.0 as i32));
    let old_b = SelectObject(hdc, brush);
    let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = RoundRect(
        hdc,
        rc.left + inset,
        rc.top + inset,
        rc.right - inset,
        rc.bottom - inset,
        radius,
        radius,
    );
    let _ = SelectObject(hdc, old_b);
    let _ = SelectObject(hdc, old_p);
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

unsafe fn draw_text_in(hdc: HDC, text: &str, rc: &RECT, font: HFONT, color: (u8, u8, u8), flags: u32) {
    let old = SelectObject(hdc, HGDIOBJ(font.0));
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, crgb(color));
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut r = *rc;
    let _ = DrawTextW(
        hdc,
        &mut wide,
        &mut r,
        DRAW_TEXT_FORMAT(flags | DT_END_ELLIPSIS.0),
    );
    let _ = SelectObject(hdc, old);
}

/// Parent-surface colour behind a button, for erasing the native face
/// outside the rounded arc. Header buttons (Start/Snapshot) sit on the
/// teal gradient band; everything else sits on the rail card.
unsafe fn button_parent_bg(hwnd: HWND) -> (u8, u8, u8) {
    let id = GetDlgCtrlID(hwnd);
    if id == IDC_STARTSTOP || id == IDC_SNAPSHOT {
        return (29, 64, 85);
    }
    C_CARD
}

fn draw_owner_button(dis: &windows::Win32::UI::Controls::DRAWITEMSTRUCT, accent: bool) {
    unsafe {
        let hdc = dis.hDC;
        let rc = dis.rcItem;
        let pressed = (dis.itemState.0 & ODS_SELECTED) != 0;
        let disabled = (dis.itemState.0 & ODS_DISABLED) != 0;
        let focused = (dis.itemState.0 & ODS_FOCUS) != 0;
        // Hover: tracked by wnd_proc (WM_MOUSEMOVE + TrackMouseEvent) and
        // stored in STATE.hot_btn; falls back to the ODA_HILITE action bit.
        let hovered = STATE
            .as_ref()
            .map(|st| st.hot_btn == dis.hwndItem.0 as usize)
            .unwrap_or(false);
        let hot = hovered || (dis.itemAction.0 & 0x0002) != 0;
        let fill = if disabled {
            C_BTNDISABLED
        } else if accent {
            if pressed { C_ACCENT_PRESS } else { C_ACCENT }
        } else if pressed {
            C_BTNDOWN
        } else if hot {
            C_BTNHOV
        } else {
            C_BTN
        };
        let dpi = STATE.as_ref().map(|s| s.dpi).unwrap_or(96);
        let radius = ((10 * dpi as i32) / 96).max(2);
        // Fill-only: no border pen ever. Separation from the raised fill.
        // Erase the whole button rect with the parent's background first:
        // the native button face (light (240,240,240)) shows through the
        // corner pixels outside the rounded arc and as a bottom row under
        // the owner-draw rect. Erasing with the parent bg (sampled via
        // WM_PARENTNOTIFY-free GetDC of the parent is overkill; the parent
        // surfaces are solid: header gradient stops and the card) —
        // we repaint the corners with the card colour for rail buttons
        // and with the header blend for header buttons, then draw the
        // rounded fill on top. Corner stitches are at most 2px and sit
        // exactly where the arc meets the parent, so a flat parent tone
        // is invisible.
        let parent_bg = button_parent_bg(dis.hwndItem);
        fill_rect_color(hdc, &rc, parent_bg);
        rounded_fill(hdc, &rc, fill, radius);
        // NOTE: no bottom strip repaint — on the header gradient it read as
        // a hard 1px line (a "border"). The rounded fill alone is correct.
        // label
        let mut buf = vec![0u16; 128];
        let len = windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(
            dis.hwndItem,
            &mut buf,
        ) as usize;
        let label = String::from_utf16_lossy(&buf[..len.min(127)]);
        let fg = if disabled {
            C_DISABLED_TEXT
        } else if accent {
            C_ACCENT_TEXT
        } else {
            C_TEXT
        };
        let font = send_font_for_hdc(dis.hwndItem);
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, crgb(fg));
        // Optical centering: Segoe UI's DT_VCENTER sits ~1px high at these
        // sizes, so nudge down 1px always; pressed adds the classic shift.
        let mut r = rc;
        r.top += 1;
        if pressed && !disabled {
            r.left += 1;
            r.top += 1;
        }
        let mut w: Vec<u16> = label.encode_utf16().collect();
        let _ = DrawTextW(
            hdc,
            &mut w,
            &mut r,
            DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0),
        );
        let _ = SelectObject(hdc, old);
        // Transient keyboard-focus ring only (ODS_FOCUS): a 2px accent
        // outline inset 2px. Otherwise no outline is ever drawn.
        if focused && !disabled {
            focus_outline(hdc, &rc, ((2 * dpi as i32) / 96).max(1), radius);
        }
    }
}

/// Erase the native combo frame band with the card colour. The combo
/// control paints its own themed border AFTER our WM_DRAWITEM fill, so the
/// band (measured: 4px, (160,160,160)) would survive owner-draw alone.
/// Called from the combo subclass in WM_PAINT before the default paint,
/// and again after it (the default paint repaints the frame).
unsafe fn erase_combo_frame(hwnd: HWND) {
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let dpi = STATE.as_ref().map(|s| s.dpi).unwrap_or(96);
    let sc = |v: i32| ((v * dpi as i32) / 96).max(1);
    let band = sc(4);
    let hdc = GetDC(Some(hwnd));
    if hdc.is_invalid() {
        return;
    }
    let top = RECT { left: rc.left, top: rc.top, right: rc.right, bottom: rc.top + band };
    let bottom = RECT { left: rc.left, top: rc.bottom - band, right: rc.right, bottom: rc.bottom };
    let left = RECT { left: rc.left, top: rc.top + band, right: rc.left + band, bottom: rc.bottom - band };
    let right = RECT { left: rc.right - band, top: rc.top + band, right: rc.right, bottom: rc.bottom - band };
    for r in [top, bottom, left, right] {
        fill_rect_color(hdc, &r, C_CARD);
    }
    // The native dropdown-button face at the right edge (measured: light
    // (240,240,240), ~15px wide at 96dpi, inset from the frame edges) is
    // painted by the combo control outside our DRAWITEM rect. Cover it
    // with the field fill so the button reads as part of the field; our
    // chevron (drawn in DRAWITEM) still shows. Width mirrors the band.
    let btn_w = sc(19);
    let btn = RECT {
        left: rc.right - band - btn_w,
        top: rc.top + band,
        right: rc.right - band,
        bottom: rc.bottom - band,
    };
    if btn.right > btn.left && btn.bottom > btn.top {
        fill_rect_color(hdc, &btn, C_INPUT);
    }
    // Chevron last: the button-face cover above would wipe the glyph drawn
    // during WM_DRAWITEM, so (re)draw it here, after the erase.
    {
        let chev = C_MUTED;
        let pen = CreatePen(PS_SOLID, ((2 * dpi as i32) / 96).max(1), crgb(chev));
        let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
        let cx = rc.right - band - sc(9);
        let cy = (rc.top + rc.bottom) / 2;
        let dx = sc(5);
        let dy = sc(4);
        let _ = MoveToEx(hdc, cx - dx, cy - dy, None);
        let _ = LineTo(hdc, cx, cy + dy);
        let _ = LineTo(hdc, cx + dx, cy - dy);
        let _ = SelectObject(hdc, old_p);
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
    let _ = ReleaseDC(Some(hwnd), hdc);
    // NOTE: no UpdateWindow here — this runs inside WM_PAINT handling;
    // forcing a nested paint re-enters the combo proc mid-paint and
    // corrupts dropdown sizing (list collapses to 2px).
}

/// Classic GWLP_WNDPROC subclass for the owner-drawn combos. The combo
/// paints its themed frame AROUND our WM_DRAWITEM fill (measured light
/// (160,160,160) band, 4px) — owner-draw alone can't remove it. After the
/// original proc paints, repaint the band with the card colour. The
/// previous wndproc is kept in GWLP_USERDATA. (SetWindowSubclass from
/// comctl32 needs a v6 manifest this exe doesn't ship, so use the classic
/// mechanism instead — it works regardless of activation.)
const GWLP_WNDPROC: windows::Win32::UI::WindowsAndMessaging::WINDOW_LONG_PTR_INDEX =
    windows::Win32::UI::WindowsAndMessaging::WINDOW_LONG_PTR_INDEX(-4);
extern "system" fn combo_frame_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let prev = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        let orig: Option<extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT> =
            std::mem::transmute(prev as usize);
        let r = match orig {
            Some(f) => f(hwnd, msg, wparam, lparam),
            None => DefWindowProcW(hwnd, msg, wparam, lparam),
        };
        if msg == WM_FIX_DROPPED_LIST {
            fix_dropped_list_size(hwnd);
            return r;
        }
        if msg == WM_PAINT {
            // Guard against re-entrancy: UpdateWindow inside the erase
            // would send a nested WM_PAINT; skip nested passes. The
            // dropdown listbox sizes itself during this same paint cycle,
            // so a nested pass can corrupt it (observed: 2px-tall list).
            static IN_ERASE: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !IN_ERASE.swap(true, std::sync::atomic::Ordering::SeqCst) {
                erase_combo_frame(hwnd);
                IN_ERASE.store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }
        r
    }
}

unsafe fn install_combo_frame_erase(hwnd: HWND) {
    let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, combo_frame_wndproc as isize);
    let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, prev);
}

/// Erase the themed frame rim around the preset-name EDIT after each paint
/// (same artifact class as the combo frame — without WS_BORDER the edit
/// still gets a light themed edge from the theme). Rim colour = card, so
/// it vanishes against the rail.
unsafe fn erase_edit_frame(hwnd: HWND) {
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let dpi = STATE.as_ref().map(|s| s.dpi).unwrap_or(96);
    let band = ((2 * dpi as i32) / 96).max(1);
    let hdc = GetDC(Some(hwnd));
    if hdc.is_invalid() {
        return;
    }
    let top = RECT { left: rc.left, top: rc.top, right: rc.right, bottom: rc.top + band };
    let bottom = RECT { left: rc.left, top: rc.bottom - band, right: rc.right, bottom: rc.bottom };
    let left = RECT { left: rc.left, top: rc.top + band, right: rc.left + band, bottom: rc.bottom - band };
    let right = RECT { left: rc.right - band, top: rc.top + band, right: rc.right, bottom: rc.bottom - band };
    for r in [top, bottom, left, right] {
        fill_rect_color(hdc, &r, C_CARD);
    }
    let _ = ReleaseDC(Some(hwnd), hdc);
}

extern "system" fn edit_frame_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let prev = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        let orig: Option<extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT> =
            std::mem::transmute(prev as usize);
        let r = match orig {
            Some(f) => f(hwnd, msg, wparam, lparam),
            None => DefWindowProcW(hwnd, msg, wparam, lparam),
        };
        if msg == WM_PAINT {
            erase_edit_frame(hwnd);
        }
        r
    }
}

unsafe fn install_edit_frame_erase(hwnd: HWND) {
    let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, edit_frame_wndproc as isize);
    let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, prev);
}

/// Expand a DRAWITEM rect to the combo window's full client rect. The
/// ODT_COMBOBOX item rect excludes the native frame band (~4px); painting
/// only it leaves the light rim visible — the "border" users see.
unsafe fn combo_full_rect(hwnd: HWND, fallback: RECT) -> RECT {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    if rc.right > rc.left && rc.bottom > rc.top {
        rc
    } else {
        fallback
    }
}

/// Draw an owner-drawn combo's collapsed field (ODT_COMBOBOX): rounded,
/// borderless fill lighter than the card, selected text padded sc(10),
/// chevron (two lines) at the right in muted color.
unsafe fn draw_combo_field(dis: &windows::Win32::UI::Controls::DRAWITEMSTRUCT) {
    let hdc = dis.hDC;
    // Paint the FULL window rect (not the frame-inset item rect) so no
    // native rim survives.
    let rc = combo_full_rect(dis.hwndItem, dis.rcItem);
    let disabled = (dis.itemState.0 & ODS_DISABLED) != 0;
    let dpi = STATE.as_ref().map(|s| s.dpi).unwrap_or(96);
    let sc = |v: i32| ((v * dpi as i32) / 96).max(1);
    let radius = ((10 * dpi as i32) / 96).max(2);
    let fill = if disabled { C_BTNDISABLED } else { C_INPUT };
    rounded_fill(hdc, &rc, fill, radius);
    // Selected item text.
    let sel = send(dis.hwndItem, CB_GETCURSEL, 0, 0).0 as i32;
    let text = if sel >= 0 {
        combo_item_text(dis.hwndItem, sel)
    } else {
        String::new()
    };
    if !text.is_empty() {
        let fg = if disabled { C_DISABLED_TEXT } else { C_TEXT };
        let font = send_font_for_hdc(dis.hwndItem);
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, crgb(fg));
        let text_rc = RECT {
            left: rc.left + sc(10),
            top: rc.top,
            right: rc.right - sc(28),
            bottom: rc.bottom,
        };
        let mut w: Vec<u16> = text.encode_utf16().collect();
        let mut tr = text_rc;
        let _ = DrawTextW(
            hdc,
            &mut w,
            &mut tr,
            DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0),
        );
        let _ = SelectObject(hdc, old);
    }
    // Chevron (∨) at the right, muted.
    let chev = if disabled { C_DISABLED_TEXT } else { C_MUTED };
    let pen = CreatePen(PS_SOLID, ((2 * dpi as i32) / 96).max(1), crgb(chev));
    let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
    let cx = rc.right - sc(16);
    let cy = (rc.top + rc.bottom) / 2 - sc(2);
    let dx = sc(5);
    let dy = sc(4);
    let _ = MoveToEx(hdc, cx - dx, cy - dy, None);
    let _ = LineTo(hdc, cx, cy + dy);
    let _ = LineTo(hdc, cx + dx, cy - dy);
    let _ = SelectObject(hdc, old_p);
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

/// Draw one dropped-list item (ODT_LISTBOX): dark raised bg, accent fill +
/// dark text when selected, text padded sc(10).
unsafe fn draw_combo_list_item(dis: &windows::Win32::UI::Controls::DRAWITEMSTRUCT) {
    let hdc = dis.hDC;
    let rc = dis.rcItem;
    let disabled = (dis.itemState.0 & ODS_DISABLED) != 0;
    let selected = (dis.itemState.0 & ODS_SELECTED) != 0;
    let dpi = STATE.as_ref().map(|s| s.dpi).unwrap_or(96);
    let sc = |v: i32| ((v * dpi as i32) / 96).max(1);
    let bg = if selected { C_ACCENT } else { C_LIST_BG };
    fill_rect_color(hdc, &rc, bg);
    let fg = if disabled {
        C_DISABLED_TEXT
    } else if selected {
        C_ACCENT_TEXT
    } else {
        C_TEXT
    };
    let text = combo_item_text(dis.hwndItem, dis.itemID as i32);
    if !text.is_empty() {
        let font = send_font_for_hdc(dis.hwndItem);
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, crgb(fg));
        let text_rc = RECT {
            left: rc.left + sc(10),
            top: rc.top,
            right: rc.right - sc(4),
            bottom: rc.bottom,
        };
        let mut w: Vec<u16> = text.encode_utf16().collect();
        let mut tr = text_rc;
        let _ = DrawTextW(
            hdc,
            &mut w,
            &mut tr,
            DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0),
        );
        let _ = SelectObject(hdc, old);
    }
}

fn draw_auto_toggle(dis: &windows::Win32::UI::Controls::DRAWITEMSTRUCT, on: bool) {
    unsafe {
        let hdc = dis.hDC;
        let rc = dis.rcItem;
        let disabled = (dis.itemState.0 & ODS_DISABLED) != 0;
        let focused = (dis.itemState.0 & ODS_FOCUS) != 0;
        let dpi = STATE.as_ref().map(|s| s.dpi).unwrap_or(96);
        let sc = |v: i32| (v * dpi as i32 / 96).max(1);
        let pill_h = sc(20);
        // Fixed switch-sized pill (not full button width: the pill used to
        // span the whole 74px button, pushing the "Auto" text outside the
        // button rect where it clipped).
        let pill_w = sc(36).min((rc.right - rc.left).max(sc(28)));
        let pill_top = rc.top + ((rc.bottom - rc.top - pill_h) / 2).max(0);
        let pill = RECT {
            left: rc.left,
            top: pill_top,
            right: rc.left + pill_w,
            bottom: pill_top + pill_h,
        };
        // v0.1.12 restyle of the "white button" the user kept pointing at:
        // that control is the per-property Auto pill. Previously the OFF
        // pill fill (38,48,61) was nearly the card colour, so visually only
        // the light-gray knob floated there — reading as a stray white
        // button. Now the OFF pill has a clearly visible mid-tone fill and a
        // DARK knob; the ON state keeps the accent pill with a light knob
        // that is unmistakably inside the coloured pill.
        let fill = if disabled {
            C_BTNDISABLED
        } else if on {
            C_ACCENT_D
        } else {
            (56, 68, 86)
        };
        // Erase the native button face first: the toggle only paints the
        // pill+knob+text, so whatever is outside them showed the light
        // themed button background (the "white Auto box" bug). The props
        // panel behind toggles is C_CARD.
        fill_rect_color(hdc, &rc, C_CARD);
        // Fill-only pill: no outline pen.
        rounded_fill(hdc, &pill, fill, pill_h);
        let knob_r = sc(7);
        let knob_cx = if on {
            pill.right - knob_r - sc(4)
        } else {
            pill.left + knob_r + sc(4)
        };
        let knob_cy = pill_top + pill_h / 2;
        let knob = RECT {
            left: knob_cx - knob_r,
            top: knob_cy - knob_r,
            right: knob_cx + knob_r,
            bottom: knob_cy + knob_r,
        };
        let knob_fill = if disabled {
            (88, 100, 116)
        } else if on {
            (240, 255, 250)
        } else {
            (22, 30, 42)
        };
        rounded_fill(hdc, &knob, knob_fill, knob_r * 2);
        // "Auto" text beside the pill.
        let text_rc = RECT {
            left: pill.right + sc(4),
            top: rc.top,
            right: rc.right,
            bottom: rc.bottom,
        };
        let fg = if disabled { C_DISABLED_TEXT } else if on { C_TEXT } else { C_MUTED };
        let font = send_font_for_hdc(dis.hwndItem);
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, crgb(fg));
        let mut w: Vec<u16> = "Auto".encode_utf16().collect();
        let mut tr = text_rc;
        let _ = DrawTextW(
            hdc,
            &mut w,
            &mut tr,
            DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0),
        );
        let _ = SelectObject(hdc, old);
        if focused && !disabled {
            let fr = RECT {
                left: rc.left + 1,
                top: rc.top + 1,
                right: rc.right - 1,
                bottom: rc.bottom - 1,
            };
            let _ = DrawFocusRect(hdc, &fr);
        }
    }
}

/// Window class name (for hover routing: only BUTTON children track).
unsafe fn get_window_class(hwnd: HWND) -> String {
    let mut buf = vec![0u16; 64];
    let len = windows::Win32::UI::WindowsAndMessaging::GetClassNameW(
        hwnd,
        &mut buf,
    ) as usize;
    String::from_utf16_lossy(&buf[..len.min(63)])
}

/// Read an EDIT control's text (WM_GETTEXT) — used for the preset-name field.
fn edit_text(hwnd: HWND) -> String {
    let len = send(hwnd, WM_GETTEXTLENGTH, 0, 0).0.max(0) as usize;
    if len == 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len + 1];
    send(hwnd, WM_GETTEXT, (len + 1) as usize, buf.as_mut_ptr() as isize);
    String::from_utf16_lossy(&buf[..len])
}

/// Confirm-before-delete for preset removal (spec: MessageBoxW warning).
fn confirm_delete_preset(parent: HWND, name: &str) -> bool {
    unsafe {
        let text: Vec<u16> = "This preset will be permanently deleted."
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let caption: Vec<u16> = format!("Delete preset \"{name}\"?")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let r = MessageBoxW(
            Some(parent),
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2,
        );
        r == IDOK
    }
}

unsafe fn send_font_for_hdc(hwnd: HWND) -> HFONT {
    // WM_GETFONT = 0x31
    HFONT(send(hwnd, 0x31, 0, 0).0 as *mut c_void)
}

// --- Window procedure ------------------------------------------------------

static mut STATE: Option<AppState> = None;

extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => LRESULT(0),
            WM_DESTROY => {
                if let Some(mut st) = STATE.take() {
                    st.save_profile();
                    st.stop_graph();
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_SIZE => {
                if let Some(st) = STATE.as_mut() {
                    layout(st);
                }
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                let mmi = &mut *(lparam.0 as *mut windows::Win32::UI::WindowsAndMessaging::MINMAXINFO);
                let dpi = STATE.as_ref().map(|s| s.dpi).unwrap_or(96);
                let sc = |v: i32| v * dpi as i32 / 96;
                mmi.ptMinTrackSize.x = sc(980);
                mmi.ptMinTrackSize.y = sc(640);
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == INIT_TIMER {
                    // One-shot deferred init: enumerate devices + auto-start
                    // preview AFTER the window is visible and painting.
                    let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
                        Some(hwnd),
                        INIT_TIMER,
                    );
                    let init = std::panic::catch_unwind(|| unsafe {
                        if let Some(st) = STATE.as_mut() {
                            crate::log_crash("startup: deferred init (refresh_devices)");
                            refresh_devices(st);
                            if st.bound.is_some() && !st.running {
                                st.start_graph();
                            }
                            layout(st);
                            crate::log_crash("startup: deferred init complete");
                        }
                    });
                    if init.is_err() {
                        crate::log_crash("startup: deferred init panicked");
                        if let Some(st) = STATE.as_mut() {
                            st.set_status(
                                "Couldn't finish starting up. See crash.log in %LOCALAPPDATA%\\GoofyCam for details.",
                            );
                        }
                    }
                } else if wparam.0 == PREVIEW_TIMER {
                    if let Some(st) = STATE.as_mut() {
                        st.tick_preview();
                    }
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !hdc.is_invalid() {
                    paint_background(hwnd, hdc);
                }
                let _ = EndPaint(hwnd, &mut ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                // The preset-name EDIT is the only control still painted this
                // way (borderless, dark input brush). Owner-drawn combos
                // paint their own fills in WM_DRAWITEM; there are no native
                // STATIC labels (all drawn by the parents).
                let hdc = HDC(wparam.0 as *mut c_void);
                let _ = SetBkMode(hdc, windows::Win32::Graphics::Gdi::OPAQUE);
                let _ = SetBkColor(hdc, crgb(C_INPUT));
                let _ = SetTextColor(hdc, crgb(C_TEXT));
                let brush = STATE
                    .as_ref()
                    .map(|st| st.brush_input)
                    .unwrap_or_else(|| HBRUSH(std::ptr::null_mut()));
                LRESULT(brush.0 as isize)
            }
            WM_MEASUREITEM => {
                // Owner-drawn combos: fixed item height sc(28).
                let mis = &mut *(lparam.0 as *mut windows::Win32::UI::Controls::MEASUREITEMSTRUCT);
                if mis.CtlType == ODT_COMBOBOX {
                    let dpi = STATE.as_ref().map(|s| s.dpi).unwrap_or(96);
                    mis.itemHeight = ((28 * dpi as i32) / 96).max(1) as u32;
                }
                LRESULT(1)
            }
            WM_MOUSEMOVE => {
                // Button hover tracking: ChildWindowFromPoint finds the
                // child under the cursor; if it's a BUTTON we haven't
                // tracked yet, arm one TrackMouseEvent(TME_LEAVE) and mark
                // it hot. WM_MOUSELEAVE (handled below) clears it.
                let pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let child = ChildWindowFromPoint(hwnd, pt);
                let child_raw = child.0 as usize;
                if let Some(st) = STATE.as_mut() {
                    // Only the direct child counts (props-panel children are
                    // nested in the panel, not in this window).
                    let is_button = !child.0.is_null()
                        && (|| {
                            let cls = get_window_class(child);
                            cls.eq_ignore_ascii_case("BUTTON")
                        })();
                    if is_button && child_raw != st.hot_btn {
                        invalidate_hwnd(HWND(child_raw as *mut c_void));
                        st.hot_btn = child_raw;
                        let mut tme = TRACKMOUSEEVENT::default();
                        tme.cbSize = std::mem::size_of::<TRACKMOUSEEVENT>() as u32;
                        tme.dwFlags = TME_LEAVE;
                        tme.hwndTrack = child;
                        let _ = TrackMouseEvent(&mut tme);
                    } else if !is_button && st.hot_btn != 0 {
                        let prev = HWND(st.hot_btn as *mut c_void);
                        st.hot_btn = 0;
                        invalidate_hwnd(prev);
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_MOUSELEAVE => {
                // Fires on the tracked child itself (posted to its queue):
                // clear the hover state and repaint just that button.
                let raw = hwnd.0 as usize;
                if let Some(st) = STATE.as_mut() {
                    if st.hot_btn == raw {
                        st.hot_btn = 0;
                        invalidate_hwnd(hwnd);
                    }
                }
                LRESULT(0)
            }
            WM_DRAWITEM => {
                let dis = &*(lparam.0 as *const windows::Win32::UI::Controls::DRAWITEMSTRUCT);
                // Routing (measured on this system): the combo sends
                // CtlType=ODT_COMBOBOX with hwndItem == the combo itself
                // for BOTH the collapsed field and every dropped list
                // item — neither field distinguishes them. Geometry does:
                // field draws are inset (~3px) inside the combo client
                // rect; list-item draws start at the listbox origin
                // (left=0, stacked) and span its full width. So: a
                // combo-typed draw whose rcItem touches the origin is a
                // list item; anything inset is the field.
                let is_list_item = dis.CtlType == ODT_LISTBOX
                    || (dis.CtlType == ODT_COMBOBOX && dis.rcItem.left <= 1);
                if dis.CtlType == ODT_COMBOBOX && !is_list_item {
                    draw_combo_field(dis);
                } else if is_list_item {
                    draw_combo_list_item(dis);
                } else if dis.CtlID >= (IDC_PROP_BASE + 20000) as u32
                    && dis.CtlID < (IDC_PROP_BASE + 30000) as u32
                {
                    // Auto pill toggles are BUTTONs too; route them by ID band
                    // (and verify the owner row actually exists).
                    let rid = (dis.CtlID - (IDC_PROP_BASE + 20000) as u32) as usize;
                    let on = STATE
                        .as_ref()
                        .and_then(|st| st.rows.get(rid))
                        .map(|r| r.auto)
                        .unwrap_or(false);
                    draw_auto_toggle(dis, on);
                } else {
                    let accent = dis.CtlID == IDC_STARTSTOP as u32;
                    draw_owner_button(dis, accent);
                }
                LRESULT(1)
            }
            WM_COMMAND => {
                handle_command(wparam, lparam);
                LRESULT(0)
            }
            WM_HSCROLL => {
                handle_hscroll(wparam, lparam);
                LRESULT(0)
            }
            WM_VSCROLL => {
                handle_vscroll(wparam, lparam);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                if handle_mouse_wheel(wparam, lparam) {
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe fn paint_background(hwnd: HWND, hdc: HDC) {
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    fill_rect_color(hdc, &rc, C_BG);
    if let Some(st) = STATE.as_ref() {
        let sc = |v: i32| st.sc(v);
        // Header band: 10 vertical bands lerping teal -> blue, blended over
        // the card colour so the banding stays subtle.
        let header = RECT { left: 0, top: 0, right: rc.right, bottom: sc(56) };
        blend_rect(hdc, &header, C_CARD);
        let bands = 10;
        let hw = (header.right - header.left).max(1);
        for i in 0..bands {
            let x0 = header.left + hw * i / bands;
            let x1 = header.left + hw * (i + 1) / bands;
            if x1 <= x0 {
                continue;
            }
            let t = if bands > 1 { i as f64 / (bands - 1) as f64 } else { 0.0 };
            let band = slider_lerp(C_ACCENT, C_ACCENT2, t);
            blend_rect(
                hdc,
                &RECT { left: x0, top: header.top, right: x1, bottom: header.bottom },
                band,
            );
        }
        let _ = FillRect(
            hdc,
            &RECT { left: 0, top: header.bottom - 1, right: rc.right, bottom: header.bottom },
            HBRUSH(CreateSolidBrush(crgb(C_BORDER)).0),
        );
        // Title + subtitle
        let fonts = &st.fonts;
        draw_text_in(
            hdc,
            "GoofyCam",
            &RECT { left: sc(20), top: sc(6), right: sc(220), bottom: sc(30) },
            fonts.title,
            C_TEXT,
            DT_LEFT.0,
        );
        draw_text_in(
            hdc,
            &format!("webcam controls · v{}", crate::update::VERSION),
            &RECT { left: sc(20), top: sc(30), right: sc(280), bottom: sc(52) },
            fonts.small,
            C_MUTED,
            DT_LEFT.0,
        );
        // Left rail card + preview card (12px radius, 1px border).
        let rail_w = sc(412);
        let rail = RECT { left: sc(12), top: sc(64), right: sc(12) + rail_w, bottom: rc.bottom - sc(40) };
        rounded_card(hdc, &rail, C_CARD, C_BORDER, sc(12));
        let prev = RECT {
            left: rail.right + sc(12),
            top: sc(64),
            right: rc.right - sc(12),
            bottom: rc.bottom - sc(40),
        };
        rounded_card(hdc, &prev, C_PREVIEW, C_BORDER, sc(12));
        // Preview inner hairline (inset 1px inside the card border).
        let inner = RECT {
            left: prev.left + 1,
            top: prev.top + 1,
            right: prev.right - 1,
            bottom: prev.bottom - 1,
        };
        stroke_rounded(hdc, &inner, (30, 41, 56), sc(11));
        // Rail section labels (drawn, letterspaced muted semibold) + status.
        draw_rail_labels(hdc, st, &rail);
        draw_status_text(hdc, st, &rc);
    }
}

unsafe fn blend_rect(hdc: HDC, r: &RECT, fg: (u8, u8, u8)) {
    // 22%-strength blend of `fg` over the header card colour.
    let base = C_CARD;
    let m = |f: u8, b: u8| -> u8 {
        (f as f64 * 0.22 + b as f64 * 0.78).round().clamp(0.0, 255.0) as u8
    };
    let c = (m(fg.0, base.0), m(fg.1, base.1), m(fg.2, base.2));
    fill_rect_color(hdc, r, c);
}

unsafe fn stroke_rounded(hdc: HDC, rc: &RECT, color: (u8, u8, u8), radius: i32) {
    let pen = CreatePen(PS_SOLID, 1, crgb(color));
    let brush = GetStockObject(windows::Win32::Graphics::Gdi::GET_STOCK_OBJECT_FLAGS(NULL_BRUSH.0 as i32));
    let old_b = SelectObject(hdc, brush);
    let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
    let _ = SelectObject(hdc, old_b);
    let _ = SelectObject(hdc, old_p);
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

unsafe fn draw_rail_labels(hdc: HDC, st: &AppState, rail: &RECT) {
    let sc = |v: i32| st.sc(v);
    let lx = rail.left + sc(12);
    let mut y = rail.top + sc(12);
    let lbl = |hdc: HDC, text: &str, y: i32, w: i32| {
        draw_text_in(
            hdc,
            &spaced_label(text),
            &RECT { left: lx, top: y, right: lx + w, bottom: y + sc(18) },
            st.fonts.small,
            C_MUTED,
            DT_LEFT.0 | DT_SINGLELINE.0,
        );
    };
    lbl(hdc, "CAMERA", y, sc(200));
    y += sc(20);
    y += sc(28) + sc(18);
    lbl(hdc, "FORMAT", y, sc(200));
    y += sc(20);
    y += sc(28) + sc(18);
    lbl(hdc, "EFFECT", y, sc(200));
    y += sc(20);
    y += sc(28) + sc(18);
    y += sc(28) + sc(16);
    lbl(hdc, "PRESETS", y, sc(200));
    y += sc(20);
    y += sc(28) + sc(6);
    y += sc(28) + sc(16);
    // Digital zoom label + live value (drawn, no STATIC).
    let dz_y = y;
    lbl(hdc, "DIGITAL ZOOM", dz_y, sc(200));
    draw_text_in(
        hdc,
        "(preview crop)",
        &RECT { left: lx + sc(150), top: dz_y, right: rail.right - sc(70), bottom: dz_y + sc(18) },
        st.fonts.small,
        C_MUTED,
        DT_LEFT.0 | DT_SINGLELINE.0,
    );
    let ztext = format!("{}%", st.digital_zoom);
    draw_text_in(
        hdc,
        &ztext,
        &RECT {
            left: rail.right - sc(12) - sc(56),
            top: dz_y + sc(20) + sc(3),
            right: rail.right - sc(12),
            bottom: dz_y + sc(20) + sc(21),
        },
        st.fonts.mono,
        C_TEXT,
        DT_RIGHT.0 | DT_SINGLELINE.0,
    );
}

unsafe fn draw_status_text(hdc: HDC, st: &AppState, rc: &RECT) {
    let sc = |v: i32| st.sc(v);
    let r = RECT {
        left: sc(12),
        top: rc.bottom - sc(32),
        right: rc.right - sc(162),
        bottom: rc.bottom - sc(10),
    };
    draw_text_in(
        hdc,
        &st.status_text,
        &r,
        st.fonts.small,
        C_MUTED,
        DT_LEFT.0 | DT_SINGLELINE.0,
    );
}

unsafe fn draw_camera_glyph(hdc: HDC, st: &AppState, rc: &RECT) {
    let sc = |v: i32| st.sc(v);
    let cx = (rc.left + rc.right) / 2;
    let cy = (rc.top + rc.bottom) / 2;
    let ink = (104, 124, 138);
    let ink2 = (78, 98, 114);
    // body: rounded rect centred above the "No preview" text
    let bw = sc(92);
    let bh = sc(64);
    let bx = cx - bw / 2;
    let by = cy - sc(108);
    let body = RECT { left: bx, top: by, right: bx + bw, bottom: by + bh };
    let brush = CreateSolidBrush(crgb(C_CARD2));
    let pen = CreatePen(PS_SOLID, 2, crgb(ink));
    let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = RoundRect(hdc, body.left, body.top, body.right, body.bottom, sc(16), sc(16));
    let _ = SelectObject(hdc, old_b);
    let _ = SelectObject(hdc, old_p);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(pen.0));
    // viewfinder bump on top
    let bump = RECT {
        left: cx - sc(18),
        top: by - sc(12),
        right: cx + sc(18),
        bottom: by + sc(4),
    };
    let brush = CreateSolidBrush(crgb(C_CARD2));
    let pen = CreatePen(PS_SOLID, 2, crgb(ink));
    let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = RoundRect(hdc, bump.left, bump.top, bump.right, bump.bottom, sc(8), sc(8));
    let _ = SelectObject(hdc, old_b);
    let _ = SelectObject(hdc, old_p);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(pen.0));
    // lens: outer ring + inner circle + highlight dot
    let lens_r = sc(20);
    let lens = RECT {
        left: cx - lens_r,
        top: cy - sc(108) + bh / 2 - lens_r,
        right: cx + lens_r,
        bottom: cy - sc(108) + bh / 2 + lens_r,
    };
    let brush = CreateSolidBrush(crgb(C_PREVIEW));
    let pen = CreatePen(PS_SOLID, 2, crgb(C_ACCENT_D));
    let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = Ellipse(hdc, lens.left, lens.top, lens.right, lens.bottom);
    let _ = SelectObject(hdc, old_b);
    let _ = SelectObject(hdc, old_p);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(pen.0));
    let inner_r = sc(9);
    let inner = RECT {
        left: cx - inner_r,
        top: lens.top + (lens.bottom - lens.top) / 2 - inner_r,
        right: cx + inner_r,
        bottom: lens.top + (lens.bottom - lens.top) / 2 + inner_r,
    };
    let brush = CreateSolidBrush(crgb(ink2));
    let pen = CreatePen(PS_SOLID, 1, crgb(ink2));
    let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = Ellipse(hdc, inner.left, inner.top, inner.right, inner.bottom);
    let _ = SelectObject(hdc, old_b);
    let _ = SelectObject(hdc, old_p);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(pen.0));
    let dot_r = sc(3).max(1);
    let dot = RECT {
        left: cx - sc(6),
        top: lens.top + sc(9),
        right: cx - sc(6) + dot_r * 2,
        bottom: lens.top + sc(9) + dot_r * 2,
    };
    let brush = CreateSolidBrush(crgb((200, 220, 230)));
    let pen = CreatePen(PS_SOLID, 1, crgb((200, 220, 230)));
    let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = Ellipse(hdc, dot.left, dot.top, dot.right, dot.bottom);
    let _ = SelectObject(hdc, old_b);
    let _ = SelectObject(hdc, old_p);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

extern "system" fn preview_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint_preview(hwnd, hdc);
                let _ = EndPaint(hwnd, &mut ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(0), // we paint everything
            WM_SIZE => {
                if let Some(st) = STATE.as_mut() {
                    let _ = st;
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe fn paint_preview(hwnd: HWND, hdc: HDC) {
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    fill_rect_color(hdc, &rc, C_PREVIEW);
    let Some(st) = STATE.as_ref() else { return };
    let fonts = &st.fonts;

    if !st.running {
        // Empty state: scale the offsets with the window DPI (they were
        // fixed pixels, so at 150%+ the two lines crowded the centre).
        // Layout: title block ends 6px above centre, subtitle fills the
        // next ~28px — clean 6px gap, both lines single-line centred.
        let cx_top = (rc.top + rc.bottom) / 2;
        let pad = st.sc(40);
        draw_text_in(
            hdc,
            "No preview",
            &RECT { left: rc.left + pad, top: cx_top - st.sc(34), right: rc.right - pad, bottom: cx_top - st.sc(6) },
            fonts.semibold,
            C_TEXT,
            DT_CENTER.0 | DT_SINGLELINE.0,
        );
        draw_text_in(
            hdc,
            "Pick a camera on the left — preview starts automatically.",
            &RECT { left: rc.left + pad, top: cx_top, right: rc.right - pad, bottom: cx_top + st.sc(28) },
            fonts.small,
            C_MUTED,
            DT_CENTER.0 | DT_SINGLELINE.0,
        );
        draw_camera_glyph(hdc, st, &rc);
        return;
    }

    let Some(g) = &st.graph else { return };
    let frame = {
        let lock = g.state.frames.lock().ok();
        lock.and_then(|s| s.clone())
    };
    let Some(mut frame) = frame else {
        draw_text_in(
            hdc,
            "Waiting for frames…",
            &RECT { left: rc.left + 40, top: (rc.top + rc.bottom) / 2 - 10, right: rc.right - 40, bottom: (rc.top + rc.bottom) / 2 + 14 },
            fonts.normal,
            C_MUTED,
            DT_CENTER.0 | DT_SINGLELINE.0,
        );
        return;
    };
    apply_effect(&mut frame, st.effect);

    let (iw, ih) = (rc.right - rc.left, rc.bottom - rc.top);
    if iw <= 0 || ih <= 0 {
        return;
    }
    // Letterbox destination preserving aspect.
    let scale = f64::min(iw as f64 / frame.width.max(1) as f64, ih as f64 / frame.height.max(1) as f64);
    let dw = ((frame.width as f64 * scale).round() as i32).max(1);
    let dh = ((frame.height as f64 * scale).round() as i32).max(1);
    let dx = rc.left + (iw - dw) / 2;
    let dy = rc.top + (ih - dh) / 2;

    // Digital zoom crop (center).
    let z = st.digital_zoom.max(100) as f64 / 100.0;
    let sw = ((frame.width as f64 / z).round() as i32).clamp(16, frame.width);
    let sh = ((frame.height as f64 / z).round() as i32).clamp(16, frame.height);
    let sx = (frame.width - sw) / 2;
    let sy = (frame.height - sh) / 2;

    // Build an aligned copy for the top-down DIB below (rows must be
    // DWORD-aligned; packed RGB24 rows usually aren't). Bounds-checked:
    // a frame whose buffer is shorter than width*height*3 (driver format
    // mismatch) renders blank rows instead of panicking.
    let stride = ((frame.width * 3 + 3) & !3) as usize;
    let mut aligned = vec![0u8; stride * frame.height.max(0) as usize];
    let row_bytes = (frame.width.max(0) as usize) * 3;
    for y in 0..(frame.height.max(0) as usize) {
        let Some(srow) = frame.rgb.get(y * row_bytes..y * row_bytes + row_bytes) else {
            break;
        };
        let drow = &mut aligned[y * stride..y * stride + srow.len()];
        drow.copy_from_slice(srow);
        // swap R<->B for DIB (DIB expects BGR)
        for px in drow.chunks_exact_mut(3) {
            px.swap(0, 2);
        }
    }
    let mut bmi = windows::Win32::Graphics::Gdi::BITMAPINFO::default();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: 40,
        biWidth: frame.width,
        biHeight: -frame.height, // top-down
        biPlanes: 1,
        biBitCount: 24,
        ..Default::default()
    };
    let n = StretchDIBits(
        hdc,
        dx,
        dy,
        dw,
        dh,
        sx,
        sy,
        sw,
        sh,
        Some(aligned.as_ptr() as *const c_void),
        &bmi,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
    let _ = n;
}

extern "system" fn props_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                // Labels/values/headers are drawn in WM_PAINT now (no native
                // statics in this panel); slipped-through combo fields still
                // get the dark input brush.
                let hdc = HDC(wparam.0 as *mut c_void);
                let _ = SetBkMode(hdc, windows::Win32::Graphics::Gdi::OPAQUE);
                let _ = SetBkColor(hdc, crgb(C_INPUT));
                let _ = SetTextColor(hdc, crgb(C_TEXT));
                let brush = STATE
                    .as_ref()
                    .map(|st| st.brush_input)
                    .unwrap_or_else(|| HBRUSH(std::ptr::null_mut()));
                LRESULT(brush.0 as isize)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                fill_rect_color(hdc, &rc, C_CARD);
                if let Some(st) = STATE.as_ref() {
                    let sc = |v: i32| st.sc(v);
                    let ph = rc.bottom - rc.top;
                    if st.rows.is_empty() {
                        draw_text_in(
                            hdc,
                            "No hardware controls on this device.",
                            &RECT { left: rc.left + sc(12), top: rc.top + sc(10), right: rc.right - sc(12), bottom: rc.top + sc(34) },
                            st.fonts.normal,
                            C_MUTED,
                            DT_LEFT.0 | DT_SINGLELINE.0,
                        );
                        draw_text_in(
                            hdc,
                            "Virtual cameras usually don't expose Zoom / Focus / Exposure.",
                            &RECT { left: rc.left + sc(12), top: rc.top + sc(32), right: rc.right - sc(12), bottom: rc.top + sc(56) },
                            st.fonts.small,
                            C_MUTED,
                            DT_LEFT.0 | DT_SINGLELINE.0,
                        );
                    } else {
                        // Section headers (drawn, letterspaced).
                        for (hy, text) in &st.section_headers {
                            let top = hy - st.props_scroll;
                            if top + sc(18) > 0 && top < ph {
                                draw_text_in(
                                    hdc,
                                    &spaced_label(text),
                                    &RECT {
                                        left: rc.left + sc(12),
                                        top,
                                        right: rc.right - sc(12),
                                        bottom: top + sc(18),
                                    },
                                    st.fonts.small,
                                    C_MUTED,
                                    DT_LEFT.0 | DT_SINGLELINE.0,
                                );
                            }
                        }
                        // Property labels (left) + value readouts (right of
                        // label line, mono tabular) for each visible row.
                        for row in &st.rows {
                            let top = row.y - st.props_scroll;
                            if top + row.height <= 0 || top >= ph {
                                continue;
                            }
                            let font = if row.emphasize {
                                st.fonts.semibold
                            } else {
                                st.fonts.normal
                            };
                            let label = row.info.id.label().to_string();
                            draw_text_in(
                                hdc,
                                &label,
                                &RECT {
                                    left: rc.left + sc(12),
                                    top: top + sc(2),
                                    right: rc.right - sc(12) - sc(80),
                                    bottom: top + sc(18),
                                },
                                font,
                                C_TEXT,
                                DT_LEFT.0 | DT_SINGLELINE.0,
                            );
                            let val = format_value(row.info.value);
                            draw_text_in(
                                hdc,
                                &val,
                                &RECT {
                                    left: rc.right - sc(12) - sc(74),
                                    top: top + sc(2),
                                    right: rc.right - sc(12),
                                    bottom: top + sc(18),
                                },
                                st.fonts.mono,
                                C_MUTED,
                                DT_RIGHT.0 | DT_SINGLELINE.0,
                            );
                        }
                    }
                }
                let _ = EndPaint(hwnd, &mut ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            // CRITICAL (dead hardware controls on real cameras): property
            // sliders and Auto toggles are children of THIS panel, so their
            // WM_HSCROLL / WM_COMMAND notifications arrive here — not at the
            // main window. Without forwarding they fall to DefWindowProc and
            // set_property is never called (sliders move, nothing happens).
            WM_HSCROLL => {
                handle_hscroll(wparam, lparam);
                LRESULT(0)
            }
            WM_COMMAND => {
                handle_command(wparam, lparam);
                LRESULT(0)
            }
            WM_VSCROLL => {
                handle_vscroll(wparam, lparam);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                if handle_mouse_wheel(wparam, lparam) {
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

const CBN_DROPDOWN: u32 = 7;
// Deferred dropped-list resize (posted to the combo, handled in its
// subclass after the combo's own show sequence completes).
const WM_FIX_DROPPED_LIST: u32 = 0x8001;

/// The dropped ComboLBox sizes itself to ~2px in this app (its cached
/// item heights read 0 despite WM_MEASUREITEM/CB_SETITEMHEIGHT — measured
/// extensively; window height DOES follow measure, list height does not).
/// On CBN_DROPDOWN, find the popup listbox (child of the combo) and size
/// it ourselves: min(count,10) items × sc(28) + borders, clamped to the
/// work area below the combo (flipping above if needed).
unsafe fn find_combo_lbox(combo: HWND) -> HWND {
    use windows::Win32::UI::WindowsAndMessaging::EnumWindows;
    // Measured: only ONE ComboLBox is visible (the dropped one), others
    // are hidden at 0-size. Its parent is the MAIN window (not the combo)
    // and GW_OWNER is null, so match by class + parent + visibility +
    // geometry (top at combo bottom, left aligned with combo left).
    static TARGET: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static FOUND: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static MAINHW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    unsafe extern "system" fn enum_cb(
        hwnd: HWND,
        _lp: LPARAM,
    ) -> windows::core::BOOL {
        use windows::Win32::UI::WindowsAndMessaging::{GetParent, IsWindowVisible};
        if !IsWindowVisible(hwnd).as_bool() {
            return windows::core::BOOL(1);
        }
        let mut buf = vec![0u16; 64];
        let n = windows::Win32::UI::WindowsAndMessaging::GetClassNameW(hwnd, &mut buf) as usize;
        if !String::from_utf16_lossy(&buf[..n.min(63)]).eq_ignore_ascii_case("ComboLBox") {
            return windows::core::BOOL(1);
        }
        // NOTE: parent is NOT the main window on this system (measured:
        // parent=0x1000c, a shell window) — do not check it. MAINHW kept
        // for potential future use; visibility already filters to the
        // single dropped listbox.
        let _ = GetParent(hwnd).unwrap_or_default();
        let _ = MAINHW.load(std::sync::atomic::Ordering::SeqCst);
        FOUND.store(hwnd.0 as usize, std::sync::atomic::Ordering::SeqCst);
        windows::core::BOOL(0)
    }
    let main_hwnd = STATE.as_ref().map(|s| s.hwnd).unwrap_or_default();
    MAINHW.store(main_hwnd.0 as usize, std::sync::atomic::Ordering::SeqCst);
    TARGET.store(combo.0 as usize, std::sync::atomic::Ordering::SeqCst);
    FOUND.store(0, std::sync::atomic::Ordering::SeqCst);
    let _ = EnumWindows(Some(enum_cb), LPARAM(0));
    let found = FOUND.load(std::sync::atomic::Ordering::SeqCst);
    let _ = TARGET.load(std::sync::atomic::Ordering::SeqCst);
    if found != 0 {
        return HWND(found as *mut c_void);
    }
    HWND(std::ptr::null_mut())
}

unsafe fn fix_dropped_list_size(combo: HWND) {
    let lb = find_combo_lbox(combo);
    if lb.0.is_null() {
        return;
    }
    let dpi = STATE.as_ref().map(|s| s.dpi).unwrap_or(96);
    let sc = |v: i32| ((v * dpi as i32) / 96).max(1);
    let count = send(combo, 0x146 /* CB_GETCOUNT */, 0, 0).0.max(0) as i32;
    let visible = count.min(10);
    let want_h = visible * sc(28) + sc(6);
    let mut rc = RECT::default();
    let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(lb, &mut rc);
    let w = (rc.right - rc.left).max(sc(80));
    // Clamp to screen work area.
    let mon = windows::Win32::Graphics::Gdi::MonitorFromWindow(
        lb,
        windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTOPRIMARY,
    );
    let mut mi = windows::Win32::Graphics::Gdi::MONITORINFO::default();
    mi.cbSize = std::mem::size_of::<windows::Win32::Graphics::Gdi::MONITORINFO>() as u32;
    let _ = windows::Win32::Graphics::Gdi::GetMonitorInfoW(mon, &mut mi);
    let work_h = mi.rcWork.bottom - mi.rcWork.top;
    let hgt = want_h.min(work_h);
    let mut y = rc.top;
    if y + hgt > mi.rcWork.bottom {
        y = (mi.rcWork.bottom - hgt).max(mi.rcWork.top);
    }
    // SWP_NOMOVE would ignore the flipped y; move only when we clamped up.
    let flags = if y != rc.top {
        windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
            windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER.0
                | windows::Win32::UI::WindowsAndMessaging::SWP_SHOWWINDOW.0,
        )
    } else {
        windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
            windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER.0
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE.0
                | windows::Win32::UI::WindowsAndMessaging::SWP_SHOWWINDOW.0,
        )
    };
    let _ = SetWindowPos(lb, None, rc.left, y, w, hgt, flags);
}

fn handle_command(wparam: WPARAM, lparam: LPARAM) {
    let id = (wparam.0 & 0xFFFF) as i32;
    let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
    // Dropped-list sizing fix (see fix_dropped_list_size): the native
    // ComboLBox collapses to 2px in this app; resize it on open. Deferred
    // via a posted message: sizing synchronously inside CBN_DROPDOWN
    // races the combo's own show sequence (it re-sizes after notifying).
    if code == CBN_DROPDOWN {
        let combo = HWND(lparam.0 as *mut c_void);
        if !combo.0.is_null() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    Some(combo),
                    WM_FIX_DROPPED_LIST,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        return;
    }
    match id {
        x if x == IDC_DEVICE && code == CBN_SELCHANGE => unsafe {
            if let Some(st) = STATE.as_mut() {
                let sel = get_combo_sel(st.device_combo);
                if sel >= 0 {
                    st.load_selected_device(sel as usize);
                }
            }
        },
        x if x == IDC_FORMAT && code == CBN_SELCHANGE => unsafe {
            if let Some(st) = STATE.as_mut() {
                let sel = get_combo_sel(st.format_combo);
                if sel >= 0 && sel as usize != st.selected_format {
                    st.selected_format = sel as usize;
                    let was_running = st.running;
                    st.stop_graph();
                    if was_running {
                        apply_format(st);
                        st.start_graph();
                    }
                    st.save_profile();
                }
            }
        },
        x if x == IDC_EFFECT && code == CBN_SELCHANGE => unsafe {
            if let Some(st) = STATE.as_mut() {
                let sel = get_combo_sel(st.effect_combo);
                st.effect = Effect::from_index(sel);
                st.save_profile();
                st.invalidate_preview();
            }
        },
        x if x == IDC_REFRESH => unsafe {
            if let Some(st) = STATE.as_mut() {
                refresh_devices(st);
            }
        },
        x if x == IDC_UPDATE => unsafe {
            if let Some(st) = STATE.as_mut() {
                check_updates_async(st);
            }
        },
        x if x == IDC_RESET => unsafe {
            if let Some(st) = STATE.as_mut() {
                st.reset_defaults();
            }
        },
        x if x == IDC_STARTSTOP => unsafe {
            if let Some(st) = STATE.as_mut() {
                if st.running {
                    st.stop_graph();
                    st.set_status("Preview stopped.");
                } else if st.bound.is_some() {
                    apply_format(st);
                    st.start_graph();
                } else {
                    st.set_status("Select a camera first.");
                }
            }
        },
        x if x == IDC_SNAPSHOT => unsafe {
            if let Some(st) = STATE.as_mut() {
                st.snapshot();
            }
        },
        x if x == IDC_SAVE => unsafe {
            if let Some(st) = STATE.as_mut() {
                st.save_profile();
                st.set_status("Settings saved for this camera — restored automatically next launch.");
            }
        },
        x if x == IDC_PRESET && code == CBN_SELCHANGE => unsafe {
            if let Some(st) = STATE.as_mut() {
                let sel = get_combo_sel(st.preset_combo);
                if sel >= 0 {
                    let name = combo_item_text(st.preset_combo, sel);
                    // Keep the name EDIT in sync with the picked preset.
                    set_text(st.preset_name_edit, &name);
                    st.apply_preset(&name);
                }
            }
        },
        x if x == IDC_PRESET_SAVE => unsafe {
            if let Some(st) = STATE.as_mut() {
                let name = edit_text(st.preset_name_edit);
                st.save_named_preset(&name);
            }
        },
        x if x == IDC_PRESET_DELETE => unsafe {
            if let Some(st) = STATE.as_mut() {
                let mut name = edit_text(st.preset_name_edit);
                if name.trim().is_empty() {
                    // Fall back to the combo selection.
                    let sel = get_combo_sel(st.preset_combo);
                    if sel >= 0 {
                        name = combo_item_text(st.preset_combo, sel);
                    }
                }
                let trimmed = name.trim().to_string();
                if trimmed.is_empty() {
                    st.set_status("Type or select a preset name, then press Delete.");
                } else if confirm_delete_preset(st.hwnd, &trimmed) {
                    st.delete_named_preset(&trimmed);
                    // Refreshed combo no longer contains it; clear the EDIT.
                    set_text(st.preset_name_edit, "");
                }
            }
        },
        x if x >= IDC_PROP_BASE + 20000 && x < IDC_PROP_BASE + 30000 => unsafe {
            let rid = (x - IDC_PROP_BASE - 20000) as usize;
            if let Some(st) = STATE.as_mut() {
                if rid < st.rows.len() {
                    // BS_AUTOCHECKBOX used to toggle itself; the owner-drawn
                    // pill is a plain BUTTON, so flip the model state here.
                    let filter = st.bound.as_ref().map(|b| b.filter.clone());
                    let row = &mut st.rows[rid];
                    // Manual-only caps: the toggle is disabled, clicks never
                    // get here; guard anyway.
                    if row.info.caps_flags & PropId::FLAG_AUTO == 0 {
                        return;
                    }
                    row.auto = !row.auto;
                    let auto = row.auto;
                    if let Some(f) = &filter {
                        let _ = set_property(f, row.info.id, row.info.value, auto);
                    }
                    row.info.flags = if auto { PropId::FLAG_AUTO } else { PropId::FLAG_MANUAL };
                    invalidate_hwnd(row.auto_toggle);
                    let lbl = row.info.id.label().to_string();
                    st.set_status(&format!("{lbl}: {}", if auto { "Auto" } else { "Manual" }));
                    st.save_profile();
                }
            }
        },
        _ => {}
    }
}

fn apply_format(st: &mut AppState) {
    let Some(bound) = &st.bound else { return };
    let Some(fmt) = st.formats.get(st.selected_format).cloned() else {
        return;
    };
    let _ = crate::directshow::set_format(&bound.filter, &fmt);
    st.set_status(&format!("Format: {}", fmt.label()));
}

fn handle_hscroll(wparam: WPARAM, lparam: LPARAM) {
    let code = (wparam.0 & 0xFFFF) as i32;
    let hwnd = HWND(lparam.0 as *mut c_void);
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        if let Some(st) = STATE.as_mut() {
            if hwnd == st.dzoom_slider {
                let cur = slider_get_pos(hwnd);
                let pos = match code {
                    SCROLL_CMD_LINEUP => cur - 1,
                    SCROLL_CMD_LINEDOWN => cur + 1,
                    SCROLL_CMD_PAGEUP => cur - 10,
                    SCROLL_CMD_PAGEDOWN => cur + 10,
                    SCROLL_CMD_TOP => 100,
                    SCROLL_CMD_BOTTOM => 400,
                    _ => cur,
                };
                let z = pos.clamp(100, 400);
                st.digital_zoom = z;
                slider_set_pos(hwnd, z);
                st.apply_digital_zoom();
                // Persist on every position-changing code, not just
                // ENDSCROLL: keyboard adjustments (arrows/PageUp/Home/End)
                // never send ENDSCROLL, so their values were lost on
                // restart ("controls work but nothing persists").
                if code == SCROLL_CMD_ENDSCROLL
                    || code == SCROLL_CMD_THUMBTRACK
                    || code == SCROLL_CMD_LINEUP
                    || code == SCROLL_CMD_LINEDOWN
                    || code == SCROLL_CMD_PAGEUP
                    || code == SCROLL_CMD_PAGEDOWN
                    || code == SCROLL_CMD_TOP
                    || code == SCROLL_CMD_BOTTOM
                {
                    st.save_profile();
                }
                return;
            }
            for row in st.rows.iter_mut() {
                if row.slider == hwnd {
                    let pos = slider_get_pos(hwnd);
                    row.info.value = pos;
                    // Dragging/keyboard moves imply manual control: clear
                    // Auto so the driver doesn't override the user's value —
                    // but only when the driver actually supports manual
                    // (caps bit). On auto-only properties forcing MANUAL
                    // makes Set() fail and nothing persists.
                    let mut auto = row.auto;
                    let value_moving = code == SCROLL_CMD_THUMBTRACK
                        || code == SCROLL_CMD_LINEUP
                        || code == SCROLL_CMD_LINEDOWN
                        || code == SCROLL_CMD_PAGEUP
                        || code == SCROLL_CMD_PAGEDOWN
                        || code == SCROLL_CMD_TOP
                        || code == SCROLL_CMD_BOTTOM;
                    if value_moving && row.info.caps_flags & PropId::FLAG_MANUAL != 0 {
                        auto = false;
                        if row.auto {
                            row.auto = false;
                            invalidate_hwnd(row.auto_toggle);
                        }
                        row.info.flags = PropId::FLAG_MANUAL;
                    }
                    if let Some(b) = &st.bound {
                        let _ = set_property(&b.filter, row.info.id, pos, auto);
                    }
                    // Live value readout (drawn in props WM_PAINT).
                    let _ = InvalidateRect(Some(st.props_hwnd), None, false);
                    // Persist on mouse release AND on any keyboard move
                    // (keyboard never sends ENDSCROLL).
                    if code == SCROLL_CMD_ENDSCROLL || value_moving {
                        st.save_profile();
                    }
                    break;
                }
            }
        }
    }
}

fn handle_vscroll(wparam: WPARAM, lparam: LPARAM) {
    let code = (wparam.0 & 0xFFFF) as i32;
    let hwnd = HWND(lparam.0 as *mut c_void);
    unsafe {
        if let Some(st) = STATE.as_mut() {
            if hwnd != st.props_hwnd {
                return;
            }
            let mut rc = RECT::default();
            let _ = GetClientRect(st.props_hwnd, &mut rc);
            let page = (rc.bottom - rc.top).max(1);
            let line = st.sc(36);
            let mut si = SCROLLINFO::default();
            si.cbSize = std::mem::size_of::<SCROLLINFO>() as u32;
            si.fMask = SIF_ALL;
            let _ = GetScrollInfo(st.props_hwnd, SCROLLBAR_CONSTANTS(1), &mut si);
            let max_scroll = (si.nMax - si.nPage as i32).max(0);
            let new_pos = match code {
                x if x == SB_LINEUP.0 => si.nPos - line,
                x if x == SB_LINEDOWN.0 => si.nPos + line,
                x if x == SB_PAGEUP.0 => si.nPos - page,
                x if x == SB_PAGEDOWN.0 => si.nPos - page * -1,
                x if x == SB_TOP.0 => 0,
                x if x == SB_BOTTOM.0 => max_scroll,
                x if x == SB_THUMBTRACK.0 => si.nTrackPos,
                _ => si.nPos,
            };
            let clamped = new_pos.clamp(0, max_scroll);
            st.props_scroll = clamped;
            si.fMask = SIF_POS;
            si.nPos = clamped;
            let _ = windows::Win32::UI::Controls::SetScrollInfo(
                st.props_hwnd,
                SCROLLBAR_CONSTANTS(1),
                &si,
                true,
            );
            st.layout_props_rows();
        }
    }
}

/// Returns true if the wheel was consumed (cursor over the props panel).
fn handle_mouse_wheel(wparam: WPARAM, _lparam: LPARAM) -> bool {
    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
    unsafe {
        let Some(st) = STATE.as_mut() else { return false };
        // Only scroll the props when the cursor is over the panel's client
        // rect; otherwise pass the wheel through (DefWindowProc).
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let _ = ScreenToClient(st.props_hwnd, &mut pt);
            let mut rc = RECT::default();
            let _ = GetClientRect(st.props_hwnd, &mut rc);
            let inside = pt.x >= rc.left
                && pt.x < rc.right
                && pt.y >= rc.top
                && pt.y < rc.bottom;
            if !inside {
                return false;
            }
        }
        let step = if delta > 0 { -st.sc(54) } else { st.sc(54) };
        let mut rc = RECT::default();
        let _ = GetClientRect(st.props_hwnd, &mut rc);
        let max_scroll = (st.props_content_h - (rc.bottom - rc.top)).max(0);
        st.props_scroll = (st.props_scroll + step).clamp(0, max_scroll);
        st.update_props_scrollbar();
        st.layout_props_rows();
        true
    }
}

fn set_update_button_text(st: &AppState, text: &str) {
    set_text(st.update_btn, text);
}

/// Two-click in-app update flow:
/// 1) Check for updates against GitHub Releases.
/// 2) If a newer direct EXE is available, download + verify it, ask for
///    confirmation, then replace this executable and relaunch via the
///    detached helper in `update.rs`.
fn check_updates_async(st: &mut AppState) {
    if st.update_busy {
        return;
    }

    if let (Some(asset), Some(version)) = (st.update_asset.clone(), st.update_version.clone()) {
        st.update_busy = true;
        set_update_button_text(st, "Updating…");
        st.set_status("Downloading the update inside GoofyCam…");
        let hwnd_raw = st.hwnd.0 as usize;
        let fallback_url = st.update_url.clone();
        std::thread::spawn(move || {
            let prepared = crate::update::download_and_verify_update(&asset, &version);
            match prepared {
                Ok(staged) => unsafe {
                    let confirmed = {
                        let text: Vec<u16> = format!(
                            "GoofyCam {version} is ready.\n\nInstall it now? The app will close, replace itself, and reopen."
                        )
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                        let cap: Vec<u16> = "Update GoofyCam"
                            .encode_utf16()
                            .chain(std::iter::once(0))
                            .collect();
                        windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                            None,
                            PCWSTR(text.as_ptr()),
                            PCWSTR(cap.as_ptr()),
                            windows::Win32::UI::WindowsAndMessaging::MB_OKCANCEL
                                | windows::Win32::UI::WindowsAndMessaging::MB_ICONQUESTION,
                        ) == windows::Win32::UI::WindowsAndMessaging::IDOK
                    };
                    if confirmed {
                        match crate::update::install_staged_update(&staged) {
                            Ok(()) => {
                                crate::log_crash(&format!(
                                    "update helper launched for v{version}; exiting for replacement"
                                ));
                                if let Some(state) = STATE.as_mut() {
                                    state.update_busy = false;
                                    state.save_profile();
                                    state.stop_graph();
                                }
                                let _ = windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
                                std::process::exit(0);
                            }
                            Err(e) => {
                                crate::log_crash(&format!("update helper failed: {e}"));
                                if let Some(state) = STATE.as_mut() {
                                    if state.hwnd.0 as usize == hwnd_raw {
                                        state.update_busy = false;
                                        set_update_button_text(state, "Check for updates");
                                        state.set_status(
                                            "Couldn't start the in-app installer. Your current version is unchanged — try again, or open the release page from this button.",
                                        );
                                    }
                                }
                            }
                        }
                    } else if let Some(state) = STATE.as_mut() {
                        if state.hwnd.0 as usize == hwnd_raw {
                            state.update_busy = false;
                            set_update_button_text(state, "Check for updates");
                            state.set_status("Update cancelled. You're still on the current version.");
                        }
                    }
                },
                Err(e) => {
                    crate::log_crash(&format!("update download/verification failed: {e}"));
                    unsafe {
                        if let Some(state) = STATE.as_mut() {
                            if state.hwnd.0 as usize == hwnd_raw {
                                state.update_busy = false;
                                set_update_button_text(state, "Check for updates");
                                if let Some(url) = fallback_url {
                                    state.update_url = Some(url);
                                    set_update_button_text(state, "Open release page");
                                    state.set_status(
                                        "Couldn't download the update inside GoofyCam. Press Open release page to get it from GitHub.",
                                    );
                                } else {
                                    state.set_status(
                                        "Couldn't download the update inside GoofyCam. Check your connection and try again.",
                                    );
                                }
                            }
                        }
                    }
                }
            }
        });
        return;
    }

    if let Some(url) = st.update_url.clone() {
        crate::update::open_url(&url);
        st.set_status("Opening the GoofyCam release page…");
        return;
    }

    st.update_busy = true;
    set_update_button_text(st, "Checking…");
    st.set_status("Checking for updates…");
    let hwnd_raw = st.hwnd.0 as usize;
    std::thread::spawn(move || {
        let outcome = crate::update::check_for_updates();
        unsafe {
            if let Some(state) = STATE.as_mut() {
                if state.hwnd.0 as usize != hwnd_raw {
                    return;
                }
                state.update_busy = false;
                set_update_button_text(state, "Check for updates");
                match outcome {
                    crate::update::UpdateOutcome::UpToDate => {
                        state.update_url = None;
                        state.update_asset = None;
                        state.update_version = None;
                        state.set_status(&format!(
                            "You're up to date (v{}).",
                            crate::update::VERSION
                        ));
                    }
                    crate::update::UpdateOutcome::Available {
                        version,
                        release_url,
                        asset,
                    } => {
                        state.update_url = Some(release_url);
                        if asset.is_some() {
                            state.update_version = Some(version.clone());
                            state.update_asset = asset;
                            set_update_button_text(state, "Install update");
                            state.set_status(&format!(
                                "GoofyCam {version} is available — press Install update to download and install it here."
                            ));
                        } else {
                            state.update_asset = None;
                            state.update_version = None;
                            set_update_button_text(state, "Open release page");
                            state.set_status(&format!(
                                "GoofyCam {version} is available, but no direct EXE asset was found — press Open release page."
                            ));
                        }
                    }
                    crate::update::UpdateOutcome::Failed(_) => {
                        state.update_asset = None;
                        state.update_version = None;
                        state.set_status(
                            "Couldn't check for updates right now. Check your connection and try again.",
                        );
                    }
                }
            }
        }
    });
}

fn refresh_devices(st: &mut AppState) {
    let combo = st.device_combo;
    send(combo, CB_RESETCONTENT, 0, 0);
    st.devices = enumerate_devices();
    let names: Vec<String> = st.devices.iter().map(|d| d.friendly_name.clone()).collect();
    for name in &names {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        send(combo, CB_ADDSTRING, 0, wide.as_ptr() as isize);
    }
    if st.devices.is_empty() {
        st.set_status("No cameras found. Plug in a camera, then press Refresh.");
        set_combo_sel(st.device_combo, -1);
        st.bound = None;
        st.refresh_rows(Vec::new());
    } else {
        let mut sel = 0usize;
        if !st.settings.last_camera_key.is_empty() {
            if let Some(pos) = st.devices.iter().position(|d| {
                d.display_name == st.settings.last_camera_key
                    || d.friendly_name == st.settings.last_camera_key
            }) {
                sel = pos;
            }
        }
        set_combo_sel(st.device_combo, sel as i32);
        st.load_selected_device(sel);
    }
}

fn layout(st: &mut AppState) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(st.hwnd, &mut rc);
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w < 200 || h < 200 {
            return;
        }
        let dpi = st.dpi;
        let sc = |v: i32| (v * dpi as i32 / 96).max(1);
        let rail_x = sc(12);
        let rail_w = sc(412);
        let rail_right = rail_x + rail_w;
        let content_top = sc(64);
        let content_bottom = h - sc(40);

        // header buttons (top-right over header band): Start + Snapshot only.
        // Refresh lives in the rail next to the device combo (moved below) —
        // it used to be positioned here too and then immediately re-moved,
        // which risked it ending up hidden behind the header buttons.
        move_child(st.startstop_btn, w - sc(252), sc(14), sc(118), sc(28));
        move_child(st.snap_btn, w - sc(126), sc(14), sc(114), sc(28));

        // left rail: device + refresh row, format, effect, reset, dzoom, props
        // (section labels are drawn by paint_background — keep the y-steps
        // in lockstep with draw_rail_labels.)
        let mut y = content_top + sc(12);
        y += sc(20);
        setup_combo(st.device_combo, rail_x + sc(12), y, rail_w - sc(24) - sc(128), sc(28));
        move_child(st.refresh_btn, rail_x + rail_w - sc(12) - sc(92), y, sc(92), sc(28));
        y += sc(28) + sc(18);

        y += sc(20);
        setup_combo(st.format_combo, rail_x + sc(12), y, rail_w - sc(24), sc(28));
        y += sc(28) + sc(18);

        y += sc(20);
        setup_combo(st.effect_combo, rail_x + sc(12), y, rail_w - sc(24), sc(28));
        y += sc(28) + sc(18);

        move_child(st.reset_btn, rail_x + sc(12), y, sc(140), sc(28));
        move_child_by_id(st, IDC_SAVE, rail_x + sc(160), y, sc(140), sc(28));
        y += sc(28) + sc(16);

        // Presets card row (label drawn in paint_background):
        // row1 = combo + Save preset; row2 = name EDIT + Delete preset.
        y += sc(20);
        setup_combo(st.preset_combo, rail_x + sc(12), y, rail_w - sc(24) - sc(128), sc(28));
        move_child_by_id(st, IDC_PRESET_SAVE, rail_x + rail_w - sc(12) - sc(120), y, sc(120), sc(28));
        y += sc(28) + sc(6);
        move_child(
            st.preset_name_edit,
            rail_x + sc(12),
            y,
            rail_w - sc(24) - sc(128),
            sc(28),
        );
        move_child_by_id(st, IDC_PRESET_DELETE, rail_x + rail_w - sc(12) - sc(120), y, sc(120), sc(28));
        y += sc(28) + sc(16);

        // digital zoom row (label + value drawn in paint_background)
        y += sc(20);
        move_child(st.dzoom_slider, rail_x + sc(12), y, rail_w - sc(24) - sc(64), sc(26));
        y += sc(26) + sc(16);

        // scrolling properties panel fills the rest of the rail
        let props_h = (content_bottom - y - sc(12)).max(sc(80));
        move_child(st.props_hwnd, rail_x + sc(12), y, rail_w - sc(24), props_h);
        st.update_props_scrollbar();
        st.layout_props_rows();

        // status bar (bottom, full width) + discreet update check at right
        // (status text itself is drawn by paint_background).
        move_child(st.update_btn, w - sc(12) - sc(150), h - sc(32), sc(150), sc(24));

        // preview pane
        let prev_x = rail_right + sc(12);
        let prev_w = (w - prev_x - sc(12)).max(sc(120));
        move_child(st.preview_hwnd, prev_x, content_top, prev_w, content_bottom - content_top);
    }
}

fn move_child_by_id(st: &AppState, id: i32, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        if let Ok(child) = windows::Win32::UI::WindowsAndMessaging::GetDlgItem(Some(st.hwnd), id) {
            if !child.0.is_null() {
                move_child(child, x, y, w, h);
            }
        }
    }
}

fn setup_combo(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    move_child(hwnd, x, y, w, h);
}

// --- Entry -----------------------------------------------------------------

/// Friendly fatal-error dialog (shown when the UI thread panics — see the
/// catch_unwind wrapper in main). Best effort; never panics itself.
pub(crate) fn show_fatal_dialog() {
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            MessageBoxW, MB_ICONERROR, MB_OK,
        };
        let text: Vec<u16> = "GoofyCam ran into a problem and had to close.\n\nDetails were written to:\n%LOCALAPPDATA%\\GoofyCam\\crash.log\n\nIf it keeps happening, please share that file with the developer."
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let cap: Vec<u16> = "GoofyCam".encode_utf16().chain(std::iter::once(0)).collect();
        let _ = MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(cap.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

pub(crate) fn run() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT(
            (-4isize) as *mut c_void,
        ));
        let icc = windows::Win32::UI::Controls::INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<windows::Win32::UI::Controls::INITCOMMONCONTROLSEX>() as u32,
            dwICC: windows::Win32::UI::Controls::INITCOMMONCONTROLSEX_ICC(
                0x0008 | 0x0040 | 0x0080,
            ),
        };
        let _ = windows::Win32::UI::Controls::InitCommonControlsEx(&icc);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let h_instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(PCWSTR::null())
            .map(|m| HINSTANCE(m.0))
            .unwrap_or_default();

        let class_name: Vec<u16> = "GoofyCamMain".encode_utf16().chain(std::iter::once(0)).collect();
        let mut wc = WNDCLASSEXW::default();
        wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        wc.style = windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(0);
        wc.lpfnWndProc = Some(wnd_proc);
        wc.hInstance = h_instance;
        wc.hCursor = LoadCursorW(None, PCWSTR(IDC_ARROW.0 as *const u16)).unwrap_or_default();
        wc.hbrBackground = HBRUSH(std::ptr::null_mut());
        wc.lpszClassName = PCWSTR(class_name.as_ptr());
        let _atom = RegisterClassExW(&wc);

        let preview_class: Vec<u16> = "GoofyCamPreview".encode_utf16().chain(std::iter::once(0)).collect();
        let mut wc2 = WNDCLASSEXW::default();
        wc2.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        wc2.style = windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(
            windows::Win32::UI::WindowsAndMessaging::CS_HREDRAW.0
                | windows::Win32::UI::WindowsAndMessaging::CS_VREDRAW.0,
        );
        wc2.lpfnWndProc = Some(preview_proc);
        wc2.hInstance = h_instance;
        wc2.hCursor = wc.hCursor;
        wc2.lpszClassName = PCWSTR(preview_class.as_ptr());
        wc2.hbrBackground = HBRUSH(std::ptr::null_mut());
        let _ = RegisterClassExW(&wc2);

        let props_class: Vec<u16> = "GoofyCamProps".encode_utf16().chain(std::iter::once(0)).collect();
        let mut wc3 = WNDCLASSEXW::default();
        wc3.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        wc3.style = windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(
            windows::Win32::UI::WindowsAndMessaging::CS_HREDRAW.0
                | windows::Win32::UI::WindowsAndMessaging::CS_VREDRAW.0,
        );
        wc3.lpfnWndProc = Some(props_proc);
        wc3.hInstance = h_instance;
        wc3.hCursor = wc.hCursor;
        wc3.lpszClassName = PCWSTR(props_class.as_ptr());
        wc3.hbrBackground = HBRUSH(std::ptr::null_mut());
        let _ = RegisterClassExW(&wc3);

        let slider_class: Vec<u16> = "GoofyCamSlider".encode_utf16().chain(std::iter::once(0)).collect();
        let mut wc4 = WNDCLASSEXW::default();
        wc4.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        wc4.style = windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(
            CS_HREDRAW.0 | CS_VREDRAW.0 | CS_DBLCLKS.0,
        );
        wc4.lpfnWndProc = Some(slider_proc);
        wc4.hInstance = h_instance;
        wc4.hCursor = wc.hCursor;
        wc4.lpszClassName = PCWSTR(slider_class.as_ptr());
        wc4.hbrBackground = HBRUSH(std::ptr::null_mut());
        let _ = RegisterClassExW(&wc4);

        let title: Vec<u16> = "GoofyCam — Webcam Control".encode_utf16().chain(std::iter::once(0)).collect();
        // Center a comfortably sized window on the primary screen.
        let (win_w, win_h) = (1240, 760);
        let (win_x, win_y) = unsafe {
            let mon = windows::Win32::Graphics::Gdi::MonitorFromWindow(
                HWND(std::ptr::null_mut()),
                windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTOPRIMARY,
            );
            let mut mi = windows::Win32::Graphics::Gdi::MONITORINFO::default();
            mi.cbSize = std::mem::size_of::<windows::Win32::Graphics::Gdi::MONITORINFO>() as u32;
            let _ = windows::Win32::Graphics::Gdi::GetMonitorInfoW(mon, &mut mi);
            let work = mi.rcWork;
            (
                work.left + ((work.right - work.left - win_w) / 2).max(0),
                work.top + ((work.bottom - work.top - win_h) / 2).max(0),
            )
        };
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 | WS_CLIPCHILDREN.0),
            win_x,
            win_y,
            win_w,
            win_h,
            None,
            None,
            Some(h_instance),
            None,
        )
        .unwrap_or_default();

        // Null main window = RegisterClass/CreateWindow failed. Running on
        // against a dead handle explains "click it, nothing happens".
        if hwnd.0.is_null() {
            crate::log_crash("main window creation failed (null HWND)");
            show_fatal_dialog();
            return;
        }
        crate::log_crash("startup: main window created");

        // Show IMMEDIATELY, before creating ~20 controls and before any
        // COM/driver calls. Previously ShowWindow ran at the very end of
        // run(), after refresh_devices/bind/read_properties/start_graph —
        // any fault there (real-camera drivers!) meant the window never
        // appeared. Visible-first + deferred init (INIT_TIMER below) means
        // even a driver fault leaves a running app with an error status.
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);

        dark_title_bar(hwnd);

        let dpi = GetDpiForWindow(hwnd).max(96);
        let fonts = make_fonts(dpi);
        let sc = |v: i32| (v * dpi as i32 / 96).max(1);

        // Buttons (owner-drawn, fill-only — no themed outline ever).
        // WS_TABSTOP on every control so IsDialogMessage tab navigation
        // reaches them.
        let refresh_btn = make_control(
            hwnd, "BUTTON", "Refresh",
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW),
            IDC_REFRESH, 0, 0, sc(92), sc(28),
        );
        send_font(refresh_btn, &fonts.semibold);
        let startstop = make_control(
            hwnd, "BUTTON", "Start preview",
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW),
            IDC_STARTSTOP, 0, 0, sc(118), sc(28),
        );
        send_font(startstop, &fonts.semibold);
        let snap_btn = make_control(
            hwnd, "BUTTON", "Take snapshot",
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW),
            IDC_SNAPSHOT, 0, 0, sc(114), sc(28),
        );
        send_font(snap_btn, &fonts.semibold);
        let reset_btn = make_control(
            hwnd, "BUTTON", "Reset defaults",
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW),
            IDC_RESET, 0, 0, sc(140), sc(28),
        );
        send_font(reset_btn, &fonts.normal);
        let _ = windows::Win32::UI::Controls::SetWindowTheme(refresh_btn, PCWSTR::null(), PCWSTR::null());
        let _ = windows::Win32::UI::Controls::SetWindowTheme(startstop, PCWSTR::null(), PCWSTR::null());
        let _ = windows::Win32::UI::Controls::SetWindowTheme(snap_btn, PCWSTR::null(), PCWSTR::null());
        let _ = windows::Win32::UI::Controls::SetWindowTheme(reset_btn, PCWSTR::null(), PCWSTR::null());

        // Combos: owner-drawn (CBS_OWNERDRAWFIXED | CBS_DROPDOWNLIST |
        // CBS_HASSTRINGS). wnd_proc WM_DRAWITEM paints the collapsed field
        // and the dropped items with borderless fills — no light themed
        // frame ever. CBS_SORT dropped: insertion order is the display
        // order (format list is sorted by the driver already).
        let selection_style = WINDOW_STYLE(
            WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED
                | CBS_HASSTRINGS,
        );
        let device_combo = make_control(
            hwnd, "COMBOBOX", "",
            selection_style,
            IDC_DEVICE, 0, 0, sc(260), sc(28),
        );
        send_font(device_combo, &fonts.normal);
        install_combo_frame_erase(device_combo);
        let format_combo = make_control(
            hwnd, "COMBOBOX", "",
            selection_style,
            IDC_FORMAT, 0, 0, sc(360), sc(28),
        );
        send_font(format_combo, &fonts.normal);
        install_combo_frame_erase(format_combo);
        let effect_combo = make_control(
            hwnd, "COMBOBOX", "",
            selection_style,
            IDC_EFFECT, 0, 0, sc(360), sc(28),
        );
        send_font(effect_combo, &fonts.normal);
        install_combo_frame_erase(effect_combo);
        // Explicit item heights (CB_SETITEMHEIGHT): wParam 0 = field,
        // wParam 1 = list items (index+1 encoding). Insurance alongside
        // WM_MEASUREITEM so dropped lists size correctly.
        for c in [device_combo, format_combo, effect_combo] {
            send(c, 0x0153 /* CB_SETITEMHEIGHT */, 0, sc(28) as isize);
            send(c, 0x0153, 1, sc(28) as isize);
        }
        for eff in ["No effect", "Grayscale", "Invert", "Sepia"] {
            let wide: Vec<u16> = eff.encode_utf16().chain(std::iter::once(0)).collect();
            send(effect_combo, CB_ADDSTRING, 0, wide.as_ptr() as isize);
        }
        set_combo_sel(effect_combo, 0);

        // Section labels are drawn by paint_background (no native STATICs).

        // Presets: owner-drawn DROPDOWNLIST combo (pick an existing preset)
        // + a separate borderless EDIT for typing a new name. Save/Delete
        // read the EDIT text (delete falls back to the combo selection).
        // Layout (layout()): row1 combo + Save preset, row2 EDIT + Delete.
        let preset_combo = make_control(
            hwnd, "COMBOBOX", "",
            selection_style,
            IDC_PRESET, 0, 0, sc(360), sc(28),
        );
        send_font(preset_combo, &fonts.normal);
        install_combo_frame_erase(preset_combo);
        send(preset_combo, 0x0153 /* CB_SETITEMHEIGHT */, 0, sc(28) as isize);
        send(preset_combo, 0x0153, 1, sc(28) as isize);
        // Borderless EDIT: no WS_BORDER (a themed frame would reintroduce
        // the light outline we're removing); dark bg via WM_CTLCOLOREDIT
        // in wnd_proc (brush_input + SetBkColor/TextColor). ES_AUTOHSCROLL
        // (0x80) keeps long names scrollable horizontally.
        let preset_name_edit = make_control(
            hwnd, "EDIT", "",
            WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | 0x0080 /* ES_AUTOHSCROLL */,
            ),
            IDC_PRESET_NAME, 0, 0, sc(260), sc(28),
        );
        send_font(preset_name_edit, &fonts.normal);
        install_edit_frame_erase(preset_name_edit);
        let _preset_save = make_control(
            hwnd, "BUTTON", "Save preset",
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW),
            IDC_PRESET_SAVE, 0, 0, sc(120), sc(28),
        );
        send_font(_preset_save, &fonts.semibold);
        let _ = windows::Win32::UI::Controls::SetWindowTheme(_preset_save, PCWSTR::null(), PCWSTR::null());
        let save_btn = make_control(
            hwnd, "BUTTON", "Save settings",
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW),
            IDC_SAVE, 0, 0, sc(140), sc(28),
        );
        send_font(save_btn, &fonts.semibold);
        let _ = windows::Win32::UI::Controls::SetWindowTheme(save_btn, PCWSTR::null(), PCWSTR::null());
        let _preset_delete = make_control(
            hwnd, "BUTTON", "Delete preset",
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW),
            IDC_PRESET_DELETE, 0, 0, sc(120), sc(28),
        );
        send_font(_preset_delete, &fonts.normal);
        let _ = windows::Win32::UI::Controls::SetWindowTheme(_preset_delete, PCWSTR::null(), PCWSTR::null());

        let dzoom_slider = make_property_slider(hwnd, IDC_DZOOM, 0, 0, sc(300), sc(26), 100, 400, 1, 100, 100);

        let props_hwnd = make_control(
            hwnd, "GoofyCamProps", "",
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | 0x00200000 /* WS_VSCROLL */),
            IDC_PROPS, 0, 0, sc(380), sc(200),
        );

        let preview_hwnd = make_control(
            hwnd, "GoofyCamPreview", "",
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0),
            IDC_PREVIEW, 0, 0, sc(600), sc(500),
        );

        // Status text is drawn by paint_background (no native STATIC).
        // Discreet update check, bottom-right of the status bar.
        let update_btn = make_control(
            hwnd, "BUTTON", "Check for updates",
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW),
            IDC_UPDATE, 0, 0, sc(150), sc(24),
        );
        send_font(update_btn, &fonts.small);

        STATE = Some(AppState {
            hwnd,
            dpi,
            fonts,
            brush_input: CreateSolidBrush(crgb(C_INPUT)),
            hot_btn: 0,
            settings: settings::load_settings(),
            devices: Vec::new(),
            bound: None,
            graph: None,
            properties: Vec::new(),
            formats: Vec::new(),
            rows: Vec::new(),
            section_headers: Vec::new(),
            selected_format: 0,
            effect: Effect::None,
            digital_zoom: 100,
            preview_hwnd,
            props_hwnd,
            props_scroll: 0,
            props_content_h: 0,
            status_text: "Ready.".to_string(),
            device_combo,
            format_combo,
            effect_combo,
            dzoom_slider,
            preset_combo,
            preset_name_edit,
            update_btn,
            update_url: None,
            update_asset: None,
            update_version: None,
            update_busy: false,
            startstop_btn: startstop,
            refresh_btn,
            reset_btn,
            snap_btn,
            running: false,
            last_frame_count: 0,
        });

        if let Some(st) = STATE.as_mut() {
            layout(st);
        }
        crate::log_crash("startup: controls created, entering message loop");

        // Deferred init: device enumeration + preview auto-start happen on
        // the first INIT_TIMER tick inside the message loop (window already
        // visible). The PREVIEW_TIMER drives frame-refresh invalidations.
        let _ = windows::Win32::UI::WindowsAndMessaging::SetTimer(Some(hwnd), INIT_TIMER, 100, None);
        let _ = windows::Win32::UI::WindowsAndMessaging::SetTimer(Some(hwnd), PREVIEW_TIMER, 33, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            // IsDialogMessage first: drives Tab navigation (WS_TABSTOP),
            // arrow-key combo/slider movement, and EDIT caret keys. When it
            // handles a message, skip Translate/Dispatch.
            if IsDialogMessageW(hwnd, &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        CoUninitialize();
    }
}

fn dark_title_bar(hwnd: HWND) {
    unsafe {
        let value: i32 = 1;
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(20),
            &value as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

