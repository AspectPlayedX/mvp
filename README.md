<div align="center">

<img src="docs/readme/mvp.svg" alt="MVP logo" width="96" height="96">

# MVP

**A minimal video player for Windows, Linux and macOS that also trims, shrinks and shares your clips.**

[![Release 1.0.1](https://img.shields.io/badge/release-1.0.1-f8d14f?style=for-the-badge&labelColor=17181b)](https://github.com/AspectPlayedX/mvp/releases/latest) [![Built with Rust](https://img.shields.io/badge/built%20with-Rust-17181b?style=for-the-badge&labelColor=17181b&logo=rust&logoColor=white)](#build-from-source)

[![Windows 10 and 11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078d4?style=flat-square)](#download) [![Linux x86_64](https://img.shields.io/badge/Linux-x86__64-f7b733?style=flat-square&logo=linux&logoColor=black)](#download) [![macOS experimental](https://img.shields.io/badge/macOS-experimental-8e8e93?style=flat-square&logo=apple&logoColor=white)](#download) [![Plays with mpv](https://img.shields.io/badge/plays%20with-mpv-691f69?style=flat-square&logo=mpv&logoColor=white)](https://mpv.io) [![Cuts with FFmpeg](https://img.shields.io/badge/cuts%20with-FFmpeg-007808?style=flat-square&logo=ffmpeg&logoColor=white)](https://ffmpeg.org)

[**Download**](https://github.com/AspectPlayedX/mvp/releases/latest) · [**Website**](https://mvp-player.pages.dev) · [Screenshots](#screenshots) · [Features](#features) · [Shortcuts](#shortcuts) · [Build from source](#build-from-source) · [Full guide](next/README.md) · [Report a bug](https://github.com/AspectPlayedX/mvp/issues/new)

<img src="docs/readme/hero.webp" alt="MVP's start screen with folders and clips, and in front of it a clip being trimmed" width="100%">

</div>

## What is MVP?

MVP is a video player for people who record clips. It opens on your latest recordings, plays them with mpv, and keeps the few edits a clip needs one right-click away: trim it, get it under an upload limit, crop it for a phone, turn it into a GIF, or upload it and copy the link.

It plays films too, with subtitles and several audio tracks, and goes on from where you stopped. There is no account, no ads and no tracking, and your clips stay on your computer until you share one.

## What it does

| Watching | Making clips |
| --- | --- |
| A start screen with your latest clips, folders and favourites | Trim to the exact frame with hardly any re-encoding |
| Look through a clip on the start screen by moving the pointer across it | Get a clip under 20, 50 or 100 MB, looking as good as that size allows |
| Step frame by frame, as smoothly backwards as forwards | Crop to 1080 × 1920 with a frame you slide into place |
| The clip's loudness drawn in the timeline | Motion blur with a live preview |
| Films go on from where you left them | Export a GIF and see its approximate size first |
| Deleted clips played and restored straight from the Recycle Bin | Merge clips with their audio tracks kept apart, and set the volume of each |
| Subtitles in the font, size and colours you choose | Upload to Catbox or Litterbox and get a link |

## Screenshots

<table>
  <tr>
    <td align="center" width="50%"><img src="docs/readme/start.webp" alt="The start screen with folders above and clips grouped by day" width="100%"><br><sub>Start screen</sub></td>
    <td align="center" width="50%"><img src="docs/readme/player.webp" alt="A clip playing, with thin controls and its loudness in the timeline" width="100%"><br><sub>Player</sub></td>
  </tr>
  <tr>
    <td align="center"><img src="docs/readme/trim.webp" alt="Trimming: a filmstrip with the kept part framed in yellow" width="100%"><br><sub>Trim</sub></td>
    <td align="center"><img src="docs/readme/menu.webp" alt="The right-click menu over a clip" width="100%"><br><sub>Right-click menu</sub></td>
  </tr>
  <tr>
    <td align="center"><img src="docs/readme/fit.webp" alt="The Fit For Discord dialog" width="100%"><br><sub>Fit For Discord</sub></td>
    <td align="center"><img src="docs/readme/vertical.webp" alt="The Vertical Crop dialog with its frame over the picture" width="100%"><br><sub>Vertical Crop</sub></td>
  </tr>
  <tr>
    <td align="center"><img src="docs/readme/gif.webp" alt="The Export As GIF dialog with the size of the file it will make" width="100%"><br><sub>Export As GIF</sub></td>
    <td align="center"><img src="docs/readme/bin.webp" alt="The Recycle Bin with six deleted clips" width="100%"><br><sub>Recycle Bin</sub></td>
  </tr>
</table>

<details>
<summary>More screenshots</summary>

<table>
  <tr>
    <td align="center" width="50%"><img src="docs/readme/blur.webp" alt="The Blur dialog with its preview" width="100%"><br><sub>Blur</sub></td>
    <td align="center" width="50%"><img src="docs/readme/subtitles.webp" alt="Visual Options for subtitles, over a film" width="100%"><br><sub>Subtitles</sub></td>
  </tr>
  <tr>
    <td align="center"><img src="docs/readme/merge.webp" alt="The Merge dialog with two clips in order" width="100%"><br><sub>Merge</sub></td>
    <td align="center"><img src="docs/readme/settings.webp" alt="The settings with the glass look" width="100%"><br><sub>Settings</sub></td>
  </tr>
</table>

</details>

## Download

| Platform | File | Needs |
| --- | --- | --- |
| Windows | `MVP-Setup.exe` | Windows 10 or 11, 64-bit. mpv and FFmpeg are included. |
| Linux | `MVP-1.0.0-linux-x86_64.tar.gz` | A system as new as Ubuntu 24.04, X11 or Wayland, with mpv and FFmpeg installed |
| macOS (experimental) | `MVP-1.0.0-macos-arm64.dmg` | Apple silicon, macOS 15 or newer. mpv and FFmpeg are included. |

Get the Windows setup from the [latest release](https://github.com/AspectPlayedX/mvp/releases/latest). The setup needs no administrator rights, lets you leave out tools you don't want, and comes with an uninstaller. It isn't code-signed yet, so SmartScreen may ask you to confirm the first start.

Linux and macOS are still at [1.0.0](https://github.com/AspectPlayedX/mvp/releases/tag/1.0.0). GIF export, the Recycle Bin on the start screen, undo for Replace Original, separate audio tracks in Merge and Vertical Crop, and the update button came with [1.0.1](https://github.com/AspectPlayedX/mvp/releases/tag/1.0.1).

<details>
<summary>Installing on Linux</summary>

| Distribution | What MVP needs |
| --- | --- |
| Ubuntu, Debian and derivatives | `sudo apt install libmpv2 ffmpeg xdg-utils` |
| Fedora | [RPM Fusion](https://rpmfusion.org/Configuration), then `sudo dnf install --allowerasing mpv-libs ffmpeg xdg-utils` |
| Arch | `sudo pacman -S --needed mpv ffmpeg xdg-utils` |
| openSUSE | `sudo zypper install libmpv2 xdg-utils opi`, then `opi codecs` |

Fedora and openSUSE ship FFmpeg without the H.264 and H.265 encoders that trimming needs, so there it comes from RPM Fusion and Packman.

Then unpack MVP and run the installer. It installs for the current user only. `./install.sh --uninstall` removes it again and keeps your settings.

```bash
tar xf MVP-1.0.0-linux-x86_64.tar.gz
cd MVP-1.0.0-linux-x86_64
./install.sh
```

On Linux, clips can't be dragged out of the window, so use Copy instead. Encoding on the graphics card works with NVIDIA and Intel, but not with AMD.

</details>

<details>
<summary>Installing on macOS</summary>

Open the disk image and drag MVP to Applications. The app isn't notarised, so macOS refuses it at first. Open it once, go to System Settings, Privacy & Security, and choose **Open Anyway** beside MVP. After that it opens like any other app.

<kbd>⌘</kbd> takes the place of <kbd>Ctrl</kbd>, and deleted clips go to the Trash. As on Linux, clips can't be dragged out of the window. To open every video with MVP, choose Set As Default in the settings.

The macOS version is new and has had far less testing than the others: please [report](https://github.com/AspectPlayedX/mvp/issues/new) what doesn't work.

</details>

## Features

**Finding clips.** The start screen has two views. Recent shows the clips you made or watched last. The other shows one folder with everything in it, grouped by day, and searches its subfolders too. Star a clip to keep it among your favourites, drag it onto a folder to move it there or, on Windows, drag it out of the window into a chat or an editor. A deleted clip goes to the Recycle Bin. Until you close the player, <kbd>Ctrl</kbd> <kbd>Z</kbd> brings it back. The Recycle Bin is also there on the start screen, before the folders: play what's in it, restore it or delete it for good.

**Trimming.** Press <kbd>T</kbd> at the start, <kbd>T</kbd> at the end and <kbd>Enter</kbd> to cut. The picture is copied as it is, apart from a short piece at the edges that is encoded again so that the clip starts and ends where you marked. That works with H.264, H.265 and AV1. Any other video starts at the keyframe before your mark.

**Fit For Discord.** Pick 20, 50 or 100 MB. MVP works out the resolution and frame rate that look best at that size, and shows both before it starts.

**Sharing.** Upload to Catbox, which keeps a file for good, or to Litterbox, which deletes it after an hour, 12 hours, a day or three days. The link is copied for you. With the userhash of a Catbox account you can also delete an upload from the player.

**Editing.** Merge several clips into one video, cut a vertical video out of a wide one, or make a single audio track louder or quieter, for playback and everything you export. Re-encode turns a clip, or the part you marked, into H.265, H.264, AV1 or VP9, on the graphics card if it can. Any video you make from a clip can take its place: Replace Original gives the new file the clip's name and date and moves the old one to the Recycle Bin. Until you close the player, <kbd>Ctrl</kbd> <kbd>Z</kbd> undoes that. Merge and Vertical Crop keep the game and the microphone on tracks of their own. Discord and phones play only the first one, so choose One Track for a clip you want to send.

**GIFs.** Press <kbd>G</kbd> to turn a clip, or the part you marked, into a GIF. Before it starts, MVP shows about how large the file will be at the resolution and frame rate you pick. GIF is also one of the formats in Export.

**Blur and upscaling.** Motion blur has every option of [Blur](https://github.com/f0e/blur), which has to be installed, and its preview follows the render. CTT Upscale enlarges a clip so that YouTube gives it a higher bitrate.

**Films.** A film goes on from where you left it, with the same audio track and subtitles. Subtitle files beside a film are found by its name, others can be dropped on the window. In Visual Options you choose how subtitles look and see it on the line being spoken.

**Make it yours.** Choose glass or solid, how see-through the glass is, the size of the start screen and the menu, and the colour of the folders. With glass, the latest clip on the start screen lights it.

**Updates.** When a newer version is out, the settings have a button for it. Nothing is installed until you press it, and Restart brings you back to your clip. 1.0.0 can't do this yet: from there, run the new setup once.

## Shortcuts

| Playback | | Clips | |
| --- | --- | --- | --- |
| Play or pause | <kbd>Space</kbd> | Mark start, then end | <kbd>T</kbd> |
| Seek | <kbd>←</kbd> <kbd>→</kbd> | Cut what's marked | <kbd>Enter</kbd> |
| Frame by frame | <kbd>,</kbd> <kbd>.</kbd> | Export what's marked | <kbd>E</kbd> |
| Slower or faster | <kbd>J</kbd> <kbd>L</kbd> | Copy | <kbd>Ctrl</kbd> <kbd>C</kbd> |
| Volume | <kbd>↑</kbd> <kbd>↓</kbd> | Rename | <kbd>F2</kbd> |
| Mute | <kbd>M</kbd> | Previous or next | <kbd>Page Up</kbd> <kbd>Page Down</kbd> |
| Fullscreen | <kbd>F</kbd> | Recycle | <kbd>Delete</kbd> |
| Start or end | <kbd>Home</kbd> <kbd>End</kbd> | Undo | <kbd>Ctrl</kbd> <kbd>Z</kbd> |
| Subtitles | <kbd>S</kbd> | Export as GIF | <kbd>G</kbd> |

Press <kbd>F1</kbd> in the player for more, or see [all shortcuts](next/README.md#shortcuts) in the full guide.

## FAQ

<details>
<summary>Does trimming cost quality?</summary>

Hardly any. The clip is copied out of the file, not encoded again, except for the short piece between the frame you marked and the next keyframe, and in MKV files sometimes the last few frames. Turn off Exact Frame in the settings to copy those too: the clip then starts at the keyframe before your mark.
</details>

<details>
<summary>Does it upload anything by itself?</summary>

No. A clip leaves your computer when you choose Share and press Upload. When you open the settings, MVP asks GitHub whether there is a newer version. Nothing about your clips goes along.
</details>

<details>
<summary>Which videos does it play?</summary>

Whatever mpv plays, among them MP4, MKV, MOV, AVI and WebM.
</details>

<details>
<summary>Does it decode on the graphics card?</summary>

Yes, if the card can. On Windows the pictures then stay there instead of being copied through memory, except with clips filmed upright on a phone. On AMD and Intel that is new in 1.0.1 and hasn't been tried on a real card yet: please [report](https://github.com/AspectPlayedX/mvp/issues/new) what looks wrong.
</details>

<details>
<summary>How much memory does it need?</summary>

About 100 MB on the start screen just after opening, and 340 MB while a 1440p clip plays at 60 FPS. That was measured with MVP 1.0.1 on Windows with an RTX 5070. Version 1.0.0 took 403 and 931 MB.
</details>

<details>
<summary>Can I have just the player?</summary>

Yes. Choose Player Only in the Windows setup. It leaves out FFmpeg, trimming and every other tool except Track Volume, which sets how loud each audio track is. That saves about 200 MB. The timeline then doesn't show the clip's loudness either. You can also leave out single tools, there or later in the settings.
</details>

## Build from source

<details>
<summary>Requirements and commands</summary>

You need [Rust](https://rustup.rs) and Git. Everything is in [`next/`](next): the player, the recoder that works on the clips, and the setup program. The [website](https://mvp-player.pages.dev) is in [`site/`](site).

**Windows.** You also need `libmpv-2.dll`, from the `mpv-dev-x86_64` archive of an [mpv build](https://github.com/shinchiro/mpv-winbuild-cmake/releases), and `ffmpeg.exe` and `ffprobe.exe` on the PATH. For the setup program, `libGLESv2.dll` too: the [full guide](next/README.md#angle) says where it comes from and what it is good for.

```powershell
git clone https://github.com/AspectPlayedX/mvp.git
cd mvp\next
cargo build --release -p player -p egl
copy "C:\path\to\libmpv-2.dll" target\release
copy "C:\path\to\libGLESv2.dll" target\release
Set-ExecutionPolicy RemoteSigned -Scope Process -Force   # lets this window run the scripts
.\scripts\install.ps1                                    # adds MVP to the Start menu
.\scripts\pack.ps1 -Ffmpeg "C:\path\to\ffmpeg\bin"       # makes target\release\MVP-Setup.exe
```

**Linux**, here on Ubuntu 24.04:

```bash
sudo apt install git build-essential pkg-config libmpv-dev libssl-dev ffmpeg
git clone https://github.com/AspectPlayedX/mvp.git
cd mvp/next
cargo build --release -p player
./scripts/install.sh
```

**macOS**, on Apple silicon with [Homebrew](https://brew.sh):

```bash
brew install mpv ffmpeg-full
git clone https://github.com/AspectPlayedX/mvp.git
cd mvp/next
./scripts/pack-mac.sh    # makes target/release/MVP-macOS-arm64.dmg
```

Run the tests with `cargo test`. On Windows they need `libmpv-2.dll` in `target\debug` as well. The same tests run on every push, on Windows and Linux. The [full guide](next/README.md) has the details.

</details>

## Contributing

Found a bug, or missing something? Open an [issue](https://github.com/AspectPlayedX/mvp/issues/new). For a clip that won't play or cut, say what recorded it.

## Credits

Made by [shujaly](https://github.com/shujaly) and [AspectPlayedX](https://github.com/AspectPlayedX).

<details>
<summary>Third-party projects</summary>

- [mpv](https://mpv.io) plays the videos, and [FFmpeg](https://ffmpeg.org) cuts and encodes them.
- The window is drawn with [egui](https://github.com/emilk/egui), on Windows through [ANGLE](https://chromium.googlesource.com/angle/angle).
- Motion blur is rendered by [Blur](https://github.com/f0e/blur).
- CTT Upscale follows the [upscaler](https://ctt.cx/video/ffmpeg/upscaling/) of Couleur Tweak Tips and can use [FSRCNNX](https://github.com/igv/FSRCNN-TensorFlow).
- Uploads go to [Catbox](https://catbox.moe) and [Litterbox](https://litterbox.catbox.moe).
- [`licences.txt`](next/scripts/licences.txt), which every download contains, has the licences of all that is built in.

</details>

## Licence

MVP is free software under the [GNU General Public License, version 3](LICENSE): use it, change it and pass it on. Whoever passes on a changed version shares its source under the same licence. It comes without any warranty.

MVP is an independent project and isn't affiliated with Discord, YouTube or any other service named here.
