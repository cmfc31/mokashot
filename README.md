<div align="center">

<img src="docs/icon.png" width="72" alt="">

# Mokashot

**A quick screenshot and video recording utility for Windows, with static and scrolling screenshots.**

One small native program made in Rust. No watermark, no account, no Electron.

[**Download the installer**](https://github.com/cmfc31/mokashot/releases/latest) · [Install](#install) · [Editor](#editor) · [Shortcuts](#shortcuts)

</div>

![Scrolling a list by hand while Mokashot stitches it into one tall picture, then opening it in the editor](docs/scrolling-capture.gif)

- **Screenshots.** Drag an area or click a window.
- **Scrolling screenshots.** Drag over the part that scrolls, even a list inside a page, and scroll it yourself. Stop wherever you like.
- **Video.** Record any area as MP4 or WebM at 30 or 60 fps, with system sound, microphone and pause.
- **Editor.** Mark up, crop and hide private details. Everything you add stays editable.
- **Text recognition.** Optional. It uses the engine built into Windows and stays on your computer.

## Install

1. Download `Mokashot.Setup.exe` from the [latest release](https://github.com/cmfc31/mokashot/releases/latest) and run it. It needs no administrator rights.
2. Windows may say it protected your PC, because the program isn't signed. Click **More info**, then **Run anyway**.
3. Mokashot waits in the tray, next to the clock.

Recording also needs [ffmpeg](https://ffmpeg.org). Everything else works without it. Install it, then restart Mokashot:

```powershell
winget install Gyan.FFmpeg
```

To remove Mokashot, use **Installed apps** in Windows Settings. Your captures and recordings stay.

It is made and tested on Windows 11. If something breaks on your setup, please [open an issue](https://github.com/cmfc31/mokashot/issues).

## Editor

![Setting the thickness of an arrow and drawing it, adding a note, then changing the color, wording and position of both](docs/editing.gif)

Arrows, lines, boxes, pen, text, highlights and hidden areas can all be changed until you close the editor:

- **Move or resize:** click an item, then drag it or its handles.
- **Thickness and font size:** hold <kbd>Shift</kbd> and turn the wheel, before or after you add something. The pointer shows the size.
- **Color:** six ready ones, or any color you like.
- **Text:** click it, then click again to retype it. Drag its dashed border to move it while typing.

**Copy** puts the picture on the clipboard and closes the editor, so you can paste right away. It doesn't save a file; press **Save** for that. To keep the editor open, turn off **Close after copying** in Settings.

## Shortcuts

| Shortcut | Does |
| --- | --- |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>S</kbd> | Screenshot |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>L</kbd> | Scrolling screenshot. Press Done or <kbd>Enter</kbd> when you have enough |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>R</kbd> | Record. Press again to start, and again to stop |

You can change them in Settings, along with the theme, folders, sound, format and frame rate.

<details>
<summary>Editor shortcuts</summary>

| Key | Does | Key | Does |
| --- | --- | --- | --- |
| V | Select | C | Crop |
| A | Arrow | L | Line |
| B | Box | P | Pen |
| T | Text | H | Highlight |
| X | Hide | Delete | Remove the selected drawing |
| Enter, F2 | Retype the selected text | Arrow keys | Move the selected drawing |
| Ctrl+C | Copy | Ctrl+S | Save |
| Ctrl+Z, Ctrl+Y | Undo, redo | Ctrl+wheel | Zoom |
| Ctrl+0, Ctrl+1 | Fit, actual size | Ctrl+plus, Ctrl+minus | Zoom in, out |
| Shift while drawing | Straight lines, squares | Shift+wheel | Font size, thickness |
| Ctrl+drag on a text | Move it, even while typing | Double-click while typing | Select a word |

</details>

<details>
<summary>Scrolling capture tips</summary>

- Went too far? Scroll back up and press **End here** to finish at the last line on screen. **Done** keeps everything.
- If the frame turns red, the page moved too far at once. Scroll back a little and it picks up again.
- **Scroll automatically** in Settings goes down to the end by itself instead.

</details>

<details>
<summary>Command line</summary>

    Mokashot --shot x,y,w,h out.png
    Mokashot --scroll x,y,w,h out.png             (by itself, to the end)
    Mokashot --scroll-by-hand x,y,w,h out.png
    Mokashot --record x,y,w,h seconds out.mp4     (or out.webm)
    Mokashot --ocr in.png out.txt
    Mokashot --edit in.png

</details>

## Build it yourself

You need [Rust](https://rustup.rs) and the Visual Studio C++ build tools. `cargo install mokashot` builds the program from [crates.io](https://crates.io/crates/mokashot), or from a copy of this repository:

```powershell
.\build.ps1          # dist\Mokashot.exe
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
- `gfx.rs` colors, text and icons; `ui.rs` windows and controls; `image.rs` pixels, files, clipboard
- `setup.rs` installer and uninstaller; `settings.rs`, `settings_window.rs` settings
- `tests\sync.py` measures sound against picture in real recordings and is run by hand; `res\icon.py` draws the icon

`MOKASHOT_THEME` set to `light` or `dark` overrides the theme, and `MOKASHOT_SHOW_BARS` lets the program's own bars show up in captures. After a crash, `%TEMP%\Mokashot-error.txt` says where it happened.

</details>

## License

[MIT](LICENSE)
