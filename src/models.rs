//! Plain data types for properties, formats, and persisted settings.

use std::collections::HashMap;

/// IAMCameraControl property ids (strmif.h CameraControlProperty).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CamCtrl {
    Pan = 0,
    Tilt = 1,
    Roll = 2,
    Zoom = 3,
    Exposure = 4,
    Iris = 5,
    Focus = 6,
}

/// IAMVideoProcAmp property ids (strmif.h VideoProcAmpProperty).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum VidCtrl {
    Brightness = 0,
    Contrast = 1,
    Hue = 2,
    Saturation = 3,
    Sharpness = 4,
    Gamma = 5,
    ColorEnable = 6,
    WhiteBalance = 7,
    BacklightCompensation = 8,
    Gain = 9,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PropId {
    Cam(CamCtrl),
    Vid(VidCtrl),
}

impl PropId {
    pub(crate) fn key(self) -> &'static str {
        match self {
            PropId::Cam(CamCtrl::Pan) => "Pan",
            PropId::Cam(CamCtrl::Tilt) => "Tilt",
            PropId::Cam(CamCtrl::Roll) => "Roll",
            PropId::Cam(CamCtrl::Zoom) => "Zoom",
            PropId::Cam(CamCtrl::Exposure) => "Exposure",
            PropId::Cam(CamCtrl::Iris) => "Iris",
            PropId::Cam(CamCtrl::Focus) => "Focus",
            PropId::Vid(VidCtrl::Brightness) => "Brightness",
            PropId::Vid(VidCtrl::Contrast) => "Contrast",
            PropId::Vid(VidCtrl::Hue) => "Hue",
            PropId::Vid(VidCtrl::Saturation) => "Saturation",
            PropId::Vid(VidCtrl::Sharpness) => "Sharpness",
            PropId::Vid(VidCtrl::Gamma) => "Gamma",
            PropId::Vid(VidCtrl::ColorEnable) => "ColorEnable",
            PropId::Vid(VidCtrl::WhiteBalance) => "WhiteBalance",
            PropId::Vid(VidCtrl::BacklightCompensation) => "BacklightCompensation",
            PropId::Vid(VidCtrl::Gain) => "Gain",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            PropId::Cam(CamCtrl::Pan) => "Pan",
            PropId::Cam(CamCtrl::Tilt) => "Tilt",
            PropId::Cam(CamCtrl::Roll) => "Roll",
            PropId::Cam(CamCtrl::Zoom) => "Zoom",
            PropId::Cam(CamCtrl::Exposure) => "Exposure",
            PropId::Cam(CamCtrl::Iris) => "Iris",
            PropId::Cam(CamCtrl::Focus) => "Focus",
            PropId::Vid(VidCtrl::Brightness) => "Brightness",
            PropId::Vid(VidCtrl::Contrast) => "Contrast",
            PropId::Vid(VidCtrl::Hue) => "Hue",
            PropId::Vid(VidCtrl::Saturation) => "Saturation",
            PropId::Vid(VidCtrl::Sharpness) => "Sharpness",
            PropId::Vid(VidCtrl::Gamma) => "Gamma",
            PropId::Vid(VidCtrl::ColorEnable) => "Color (on/off)",
            PropId::Vid(VidCtrl::WhiteBalance) => "White balance",
            PropId::Vid(VidCtrl::BacklightCompensation) => "Backlight compensation",
            PropId::Vid(VidCtrl::Gain) => "Gain",
        }
    }

    /// Auto/Manual combination flags used by IAMCameraControl/IAMVideoProcAmp.
    pub(crate) const FLAG_AUTO: i32 = 0x1;
    pub(crate) const FLAG_MANUAL: i32 = 0x2;
}

/// One property as reported by the driver (GetRange + Get).
#[derive(Clone, Debug)]
pub(crate) struct PropertyInfo {
    pub(crate) id: PropId,
    pub(crate) min: i32,
    pub(crate) max: i32,
    pub(crate) step: i32,
    pub(crate) default: i32,
    pub(crate) caps_flags: i32,
    pub(crate) value: i32,
    pub(crate) flags: i32,
}

/// One video format from IAMStreamConfig.
#[derive(Clone, Debug)]
pub(crate) struct VideoFormat {
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) fps_x100: i64,
    pub(crate) subtype_fourcc: u32,
    pub(crate) media_type_index: usize,
}

impl VideoFormat {
    pub(crate) fn label(&self) -> String {
        let fps = self.fps_x100 as f64 / 100.0;
        let fps_txt = if (fps.fract()).abs() < 0.005 {
            format!("{}", fps.round() as i64)
        } else {
            format!("{fps:.2}")
        };
        format!("{}x{} @ {} fps", self.width, self.height, fps_txt)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PropertyState {
    pub(crate) value: i32,
    pub(crate) auto: bool,
}

/// A named, user-saved snapshot of one camera's settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PresetData {
    pub(crate) properties: HashMap<String, PropertyState>,
    pub(crate) format_label: String,
    pub(crate) digital_zoom_percent: i32, // 100 == off
    pub(crate) effect: i32,               // 0 none, 1 gray, 2 invert, 3 sepia
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CameraProfile {
    pub(crate) properties: HashMap<String, PropertyState>,
    pub(crate) format_label: String,
    pub(crate) digital_zoom_percent: i32, // 100 == off
    pub(crate) effect: i32,               // 0 none, 1 gray, 2 invert, 3 sepia
    /// Named presets saved for this camera.
    pub(crate) presets: HashMap<String, PresetData>,
}

impl Default for CameraProfile {
    fn default() -> Self {
        CameraProfile {
            properties: HashMap::new(),
            format_label: String::new(),
            digital_zoom_percent: 100,
            effect: 0,
            presets: HashMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub(crate) cameras: HashMap<String, CameraProfile>,
    pub(crate) last_camera_key: String,
}

/// Image filter applied to preview frames (pixel effects only — no face ML).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    None = 0,
    Grayscale = 1,
    Invert = 2,
    Sepia = 3,
}

impl Effect {
    pub(crate) fn from_index(i: i32) -> Self {
        match i {
            1 => Effect::Grayscale,
            2 => Effect::Invert,
            3 => Effect::Sepia,
            _ => Effect::None,
        }
    }
}
