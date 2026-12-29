<div align="center">

<img src="docs/icon.png" width="72" alt="">

# ScrollSnap

**Scrolling screenshots, an editor and screen recording for Windows, made in Rust.**

One small native program with no watermark, no account and no Electron.

[**Download the installer**](https://github.com/cmfc31/scroll-snap/releases/latest) · [Shortcuts](#shortcuts) · [Build it yourself](#build-it-yourself)

</div>

![Scrolling a list by hand while ScrollSnap stitches it into one tall picture, then opening it in the editor](docs/scrolling-capture.gif)

## What it does

- **Scrolling capture.** Drag over the part that scrolls, even a list inside a page, and scroll it yourself. Stop wherever you like.
- **Screenshots.** Drag an area or click a window.
- **Editor.** Crop, arrows, boxes, text, highlights, and a tool that hides private details.
- **Recording.** MP4 or WebM at 30 or 60 fps, with system sound, microphone and pause.
- **Text recognition.** Optional. Uses the engine built into Windows and stays on your computer.

![The editor with an arrow, a box, a note and a hidden menu entry](docs/editor.png)

## Install

1. Download `ScrollSnap.Setup.exe` from the [latest release](https://github.com/cmfc31/scroll-snap/releases/latest) and run it. It needs no administrator rights.
2. Windows may say it protected your PC, because the program isn't signed. Click **More info**, then **Run anyway**.
3. ScrollSnap waits in the tray, next to the clock.

Recording also needs [ffmpeg](https://ffmpeg.org). Everything else works without it. Install it, then restart ScrollSnap:

```powershell
winget install Gyan.FFmpeg
```

To remove ScrollSnap, use **Installed apps** in Windows Settings. Your captures and recordings stay.

It is made and tested on Windows 11. If something breaks on your setup, please [open an issue](https://github.com/cmfc31/scroll-snap/issues).

## Shortcuts

| Shortcut | Does |
| --- | --- |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>S</kbd> | Screenshot |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>L</kbd> | Scrolling capture. Press Done or <kbd>Enter</kbd> when you have enough |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>R</kbd> | Record. Press again to start, and again to stop |

You can change them in Settings.

<details>
<summary>Editor shortcuts</summary>

| Key | Does | Key | Does |
| --- | --- | --- | --- |
| V | Select | C | Crop |
| A | Arrow | L | Line |
| B | Box | P | Pen |
| T | Text | H | Highlight |
| X | Hide | Delete | Remove the selected drawing |
| Ctrl+C | Copy | Ctrl+S | Save |
| Ctrl+Z, Ctrl+Y | Undo, redo | Ctrl+wheel | Zoom |
| Ctrl+0, Ctrl+1 | Fit, actual size | Shift while drawing | Straight lines, squares |

</details>

<details>
<summary>Scrolling capture tips</summary>

- Went too far? Scroll back up and press **End here** to finish at the last line on screen. **Done** keeps everything.
- If the frame turns red, the page moved too far at once. Scroll back a little and it picks up again.
- **Scroll automatically** in Settings goes down to the end by itself instead.

</details>

<details>
<summary>Command line</summary>

    ScrollSnap --shot x,y,w,h out.png
    ScrollSnap --scroll x,y,w,h out.png             (by itself, to the end)
    ScrollSnap --scroll-by-hand x,y,w,h out.png
    ScrollSnap --record x,y,w,h seconds out.mp4     (or out.webm)
    ScrollSnap --ocr in.png out.json
    ScrollSnap --edit in.png

</details>

![Recording settings](docs/settings.png)

## Build it yourself

You need [Rust](https://rustup.rs) and the Visual Studio C++ build tools.

```powershell
.\build.ps1          # dist\ScrollSnap.exe
.\build.ps1 -Test    # runs the tests first
.\build.ps1 -Share   # the installer
```

It is written in Rust on plain Win32, Direct2D and DirectWrite through the [`windows`](https://crates.io/crates/windows) crate. Recordings are encoded by ffmpeg.

<details>
<summary>Where things are</summary>

- `stitch.rs` joins frames; `scroll.rs` scrolls, watches and shows the strip
- `picker.rs` area selection; `app.rs` tray, shortcuts, menu
- `recordbar.rs` recording bar; `record.rs` drives ffmpeg; `audio.rs` system sound and microphone
- `editor.rs` editor; `shapes.rs` drawings, undo, export; `ocr.rs` text recognition
- `gfx.rs` colours, text and icons; `ui.rs` windows and controls; `image.rs` pixels, files, clipboard
- `setup.rs` installer and uninstaller; `settings.rs`, `settings_window.rs` settings
- `tests\sync.py` measures sound against picture in real recordings and is run by hand; `res\icon.py` draws the icon

`SCROLLSNAP_THEME` set to `light` or `dark` overrides the Windows theme, and `SCROLLSNAP_SHOW_BARS` lets the program's own bars show up in captures. After a crash, `%TEMP%\ScrollSnap-error.txt` says where it happened.

</details>

## License

[MIT](LICENSE)
