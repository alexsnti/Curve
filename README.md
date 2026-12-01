# Curve — free film negative converter

[Français](README.fr.md) · English

**Curve turns scans of your film negatives into positive photos, ready to share or retouch.**
It is a free desktop app for Windows and macOS: no subscription, no account, everything runs on your computer.

Works with color negatives, black-and-white negatives and slides, from a camera scan
(RAW, TIFF, JPEG) or a dedicated film scanner.

[**Download the latest release**](https://github.com/alexsnti/Curve/releases/latest)

## What Curve does

- **Convert negatives to positives**: color, black-and-white or slide, with film profiles and print styles
- **Crop** to the useful area, without the film borders: Curve can suggest a frame when you open a scan
- **Retouch**: exposure, color, tone curve, detail, grain, vignetting, color grading, HSL, and Lightroom presets (`.xmp`, `.lrtemplate`)
- **Remove dust** with a healing brush: one click per spot, with zoom
- **Export** to 16-bit TIFF (sRGB) or JPEG
- **Speaks English, French and Spanish**: pick the language at the top right

Curve reads TIFF and JPEG scans, and RAW files from most cameras (RAF, NEF, CR3, ARW, DNG…).
Scanning negatives with a digital camera (DSLR or mirrorless, "camera scanning") is a first-class use case.

## How to use it

1. **Open** a scan: use the Open button, or drag the file into the window.
2. Check the **crop**: Curve suggests a frame. Adjust it with the handles, then **Apply**.
3. Set up the **conversion** (film type, color, light and contrast).
4. To retouch, click **Go to retouching**: the positive image opens in the Retouch step.
5. **Export** to TIFF or JPEG.

Shortcuts: **Ctrl+O** open, **Ctrl+E** export, **N** switch between converted and original,
**Enter** confirm a crop, **Esc** cancel.

## Install

Download the installer from the [Releases page](https://github.com/alexsnti/Curve/releases/latest):

- **Windows**: run `Curve-Setup-*.exe` (or unzip the portable build). Windows may warn that the app is unsigned: click *More info*, then *Run anyway*.
- **macOS**: open `Curve-*.dmg` and drag Curve into Applications. On first launch, right-click Curve and choose *Open*.

## Build from source

Curve is written in Rust. Install the [Rust toolchain](https://rustup.rs), then from the project folder:

```powershell
cargo run --release -p curve-gui
```

The first build takes a few minutes.

## License

Not defined yet.
