<div align="center">

<img src="next/scripts/mvp-next.svg" width="96" alt="Mvp logo">

# Mvp

**A minimal video player that also trims, shrinks and shares your clips.**

Windows and Linux · Built in Rust on [libmpv](https://mpv.io) and [egui](https://github.com/emilk/egui)

[Features](#features) · [Install](#install) · [Shortcuts](#shortcuts) · [Full guide](next/README.md)

<br>

<img src="docs/player.webp" width="860" alt="A video playing in Mvp, with thin controls and the clip's loudness drawn in the seek bar">

</div>

## Features

### Trim without losing quality

Press <kbd>T</kbd> at the start, <kbd>T</kbd> at the end and <kbd>Enter</kbd> to cut. The clip is copied, not re-encoded. For a start on the exact frame you marked, only the moment up to the next keyframe is encoded again.

<div align="center">
<img src="docs/trim.webp" width="860" alt="Trimming in Mvp: a filmstrip with the kept part framed in yellow">
</div>

### Find any clip fast

Recent clips, folders, favourites, search and sorting. Drag clips into a folder, or straight out of the window into a chat or an editor.

<div align="center">
<img src="docs/start.webp" width="860" alt="The start screen of Mvp, with folders and clip thumbnails">
</div>

### Get it ready to share

<table>
<tr>
<td width="50%" align="center"><img src="docs/fit.webp" alt="The Fit For Discord dialog"><br><b>Fit For Discord</b><br>Under 20, 50 or 100 MB, at the best picture that fits</td>
<td width="50%" align="center"><img src="docs/vertical.webp" alt="The Vertical Crop dialog"><br><b>Vertical Crop</b><br>Any 9:16 part of the picture, as 1080 × 1920</td>
</tr>
</table>

### And in the right-click menu

| | |
|---|---|
| **Share** | Upload to Catbox or Litterbox and get a link |
| **Merge** | Join several clips, or parts of them, into one video |
| **Re-encode** | H.265, H.264, AV1 or VP9, on the graphics card if it can |
| **Blur** | Motion blur with a live preview, using [Blur](https://github.com/f0e/blur) |
| **CTT Upscale** | Upscale for a higher bitrate on YouTube |
| **Track Volume** | Make each audio track louder or quieter |

## Install

There is no ready-made download yet, so it is built from source with [Rust](https://rustup.rs).

### Windows

You need two things besides Rust:

- **`libmpv-2.dll`**, from the `mpv-dev-x86_64` archive of an [mpv build](https://github.com/shinchiro/mpv-winbuild-cmake/releases)
- **`ffmpeg.exe` and `ffprobe.exe`** on the PATH, for trimming and everything else that makes a file

```powershell
cd next
cargo build --release -p player
```

Copy `libmpv-2.dll` into `next\target\release`, then:

```powershell
.\scripts\install.ps1
```

This adds it to the Start menu and opens Windows' Default Apps page, where you can make it your default player.

To make one setup file for others, with libmpv and ffmpeg already in it, name the folder ffmpeg is in:

```powershell
.\scripts\pack.ps1 -Ffmpeg "C:\path\to\ffmpeg\bin"
```

It lands in `next\target\release\Mvp-Setup.exe`, needs no administrator, and comes with an uninstaller.

### Linux

Ubuntu 24.04 or newer, or anything as recent, on X11 or Wayland:

```sh
sudo apt install build-essential pkg-config libmpv-dev libssl-dev ffmpeg
cd next
cargo build --release -p player
./scripts/install.sh
```

> [!NOTE]
> The installed app is still called **Mvp Next**.

## Shortcuts

| Playback | | Clips | |
|---|---|---|---|
| Play or pause | <kbd>Space</kbd> | Mark start, then end | <kbd>T</kbd> |
| Seek | <kbd>←</kbd> <kbd>→</kbd> | Cut | <kbd>Enter</kbd> |
| Frame by frame | <kbd>,</kbd> <kbd>.</kbd> | Export | <kbd>E</kbd> |
| Slower or faster | <kbd>J</kbd> <kbd>L</kbd> | Copy | <kbd>Ctrl</kbd> <kbd>C</kbd> |
| Volume | <kbd>↑</kbd> <kbd>↓</kbd> | Previous or next | <kbd>Page Up</kbd> <kbd>Page Down</kbd> |
| Mute | <kbd>M</kbd> | Recycle | <kbd>Delete</kbd> |
| Fullscreen | <kbd>F</kbd> | Undo | <kbd>Ctrl</kbd> <kbd>Z</kbd> |

Press <kbd>F1</kbd> in the player for all of them.

## In this repository

| Folder | |
|---|---|
| [`next/`](next) | Mvp as shown here: the player and its recoder. [Full guide](next/README.md) |
| [`player/`](player), [`recoder/`](recoder) | The first version, which still builds and runs beside it |

Run the tests with `cargo test`, in `next/` or here for the first version.

<div align="center">
<br>

Made by [AspectPlayedX](https://github.com/AspectPlayedX) and [shujaly](https://github.com/shujaly)

</div>
