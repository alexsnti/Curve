# Curve: a free film negative converter

[Français](README.fr.md) · English

Curve turns scans of film negatives into positives. It's a desktop app for Windows and macOS, free, with no account and no subscription, and your files stay on your computer.

It works with color negatives, black-and-white negatives and slides, whether you scanned them on a film scanner or photographed them with a digital camera.

[**Download the latest release**](https://github.com/alexsnti/Curve/releases/latest)

## How it works

Cropping comes first, and it matters more than it looks: the film borders throw off the analysis, so Curve suggests a frame when you open a scan and you adjust it with the handles.

Then you set up the conversion: film type, paper, brightness and color. Curve inverts the scan using the film's density instead of a plain invert, which is why colors hold up.

Color negatives are rendered by default in **Print** mode, which simulates a darkroom color print. The negative filters the light of a paper with its own contrast and dyes. You adjust brightness, contrast and color (blue ↔ yellow, green ↔ magenta), which are the enlarger's exposure, paper grade and filters. Color balance is automatic by default. **Same balance for the whole roll** gives every open frame one shared balance, so a sunset stays warm instead of being neutralized. The **Tone curve** mode remains available, with film looks and print styles.

The paper menu offers six real stocks: Kodak Endura Premier (the default), Portra Endura, Supra Endura, Ektacolor Edge, Fujifilm Crystal Archive Type II and the Kodak Vision 2383 cinema print film. Their data come from [spektrafilm](https://github.com/andreavolpato/spektrafilm) by Andrea Volpato, digitized from the manufacturers' datasheets, and are adapted to Curve's print model.

To match the paper to your film, photograph a ColorChecker on it and fit a paper with the command-line tool. Then load the paper file in the Print section.

The `curve` command is installed next to the app: in `C:\Program Files\Curve` on Windows, in `Curve.app/Contents/MacOS` on macOS:

```powershell
curve calib chart.tif --corners "x,y;x,y;x,y;x,y" --negative-scan --model print --fit --paper-out paper.json
```

When the positive looks right, you move on to retouching. Exposure, color, tone curve, detail, grain, vignetting, color grading and HSL are all there, and Lightroom presets (`.xmp`, `.lrtemplate`) import as they are. Your own settings save as presets too, from the Conversion tab (film, rendering, paper and print settings) and from the Retouch tab. A healing brush removes dust: one click per spot, with zoom. Export is 16-bit TIFF (sRGB) or JPEG.

The interface comes in English, French and Spanish; the language menu is at the top right.

## Formats

Curve opens TIFF, JPEG and RAW (RAF, NEF, CR3, ARW, DNG and others). Fuji RAF files are the ones tested most; other brands go through the same decoder but have seen less testing, so tell us if one looks wrong.

## Using it

1. **Open** a scan with the Open button, or drag the file into the window.
2. Check the **crop**. Adjust the suggested frame with the handles, then **Apply**.
3. Set up the **conversion**.
4. Click **Go to retouching** to open the positive image and edit it.
5. **Export** to TIFF or JPEG.

Shortcuts: **Ctrl+O** open, **Ctrl+E** export, **N** switch between converted and original, **Enter** confirm a crop, **Esc** cancel.

## Install

Grab the installer from the [Releases page](https://github.com/alexsnti/Curve/releases/latest).

- **Windows**: run `Curve-Setup-*.exe`, or unzip the portable build. The app isn't signed yet, so Windows will warn you: click *More info*, then *Run anyway*.
- **macOS**: open `Curve-*.dmg` and drag Curve into Applications. On first launch, right-click Curve and choose *Open*.

## Build from source

Curve is written in Rust. Install the [Rust toolchain](https://rustup.rs), then run this from the project folder:

```powershell
cargo run --release -p curve-gui
```

The first build takes a few minutes.

## Credits

The built-in Kodak and Fujifilm papers are derived from [spektrafilm](https://github.com/andreavolpato/spektrafilm) by Andrea Volpato, licensed [CC BY-SA 4.0](crates/curve-core/papers/SPEKTRAFILM_LICENSE.txt), and modified (fitted to Curve's print model, see [CHANGELOG](crates/curve-core/papers/CHANGELOG.txt)). These paper files stay under CC BY-SA 4.0.

## License

None yet.
