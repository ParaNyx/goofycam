# GoofyCam

A friendly Windows webcam control panel — hardware camera settings, real Zoom, presets, and a clean preview, in one small native app.

![GoofyCam v0.1.0](docs/screenshot.png)

## What it does

GoofyCam talks to your webcam through DirectShow (`IAMCameraControl` / `IAMVideoProcAmp` / `IAMStreamConfig`):

- **Every hardware control your camera offers** — Pan, Tilt, Roll, **Zoom**, Exposure, Iris, Focus, Brightness, Contrast, Hue, Saturation, Sharpness, Gamma, Color on/off, White balance, Backlight compensation, Gain — each as a slider with its own **Auto/Manual toggle** (locked when the driver is manual-only; dragging a slider switches that control to Manual so the driver doesn't fight you).
- **Formats** — pick resolution/FPS from what the camera actually advertises.
- **Digital zoom** — a preview-crop zoom (100–400%) for cameras without optical zoom. Note: this one only affects GoofyCam's preview; hardware Zoom changes the camera itself.
- **Preview effects** — grayscale, invert, sepia on the preview, plus one-click snapshots (saved as BMP next to the app).
- **Per-camera memory** — settings save automatically per camera and restore on launch. **Named presets** per camera too: type a name, press *Save preset*, pick it later to reapply.
- **Update checking built in** — the little *Check for updates* button (bottom-right) checks GitHub Releases and tells you when a newer version is out.

## Download

Grab `GoofyCam.exe` from the [latest release](https://github.com/ParaNyx/goofycam/releases/latest) and run it — no install, no dependencies (it's a single self-contained binary; you might get a SmartScreen prompt on first run since it's unsigned).

## Build from source

Requires the Rust toolchain (MSVC target) with the Windows SDK.

```powershell
cargo build --release
# -> target\release\GoofyCam.exe
```

Handy modes:

```powershell
GoofyCam.exe --version     # print version
GoofyCam.exe --probe       # read-only device/property/format dump (no preview, no camera LED)
GoofyCam.exe --graphtest   # exercise the preview graph on the first device
```

## How settings persist

- Hardware values are written to the camera driver immediately.
- GoofyCam also saves them (with their Auto/Manual state) per camera in `%LOCALAPPDATA%\GoofyCam\settings.json`, and reapplies them automatically whenever that camera is opened — across app restarts and reboots.
- Some drivers reset their own values on reboot/unplug; GoofyCam's saved profile still restores them as soon as GoofyCam opens the camera.

Profiles are keyed by the camera's stable device path, so unplugging and replugging into the same port keeps your settings. Different USB port = treated as a new camera (by design — press *Refresh* after replugging).

## Notes & honest limits

- **Virtual cameras** (OBS Virtual Camera, Camo, etc.) usually expose no hardware controls and no format list until their host app is running — GoofyCam shows preview + digital zoom for those and disables the hardware sliders with an explanation.
- **Digital zoom and effects are preview-only.** Hardware Zoom/Focus/etc. change the camera for every app; the digital crop and grayscale/invert/sepia only affect GoofyCam's own preview window (snapshots include the effect).
- If the preview can't start, another app probably has the camera open — close it there and press *Start preview* again.

## License

MIT — see [LICENSE](LICENSE).
