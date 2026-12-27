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

MVP is a video player for people who record clips. It opens on your latest recordings, and what a clip needs before you send it is one right-click away: trim it, get it under an upload limit, crop it for a phone, or upload it and copy the link. <kbd>G</kbd> turns it into a GIF.

It plays films too, with subtitles and several audio tracks. MVP uses [mpv](https://mpv.io) to play videos and [FFmpeg](https://ffmpeg.org) to cut and encode them. There are no ads, no tracking and nothing to sign up for, and your clips stay on your computer until you share one.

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
| Linux | `MVP-1.0.1-linux-x86_64.tar.gz` | A system as new as Ubuntu 24.04, X11 or Wayland, with mpv and FFmpeg installed |
| macOS (experimental) | `MVP-1.0.1-macos-arm64.dmg` | Apple silicon, macOS 15 or newer. mpv and FFmpeg are included. |

All three are in the [latest release](https://github.com/AspectPlayedX/mvp/releases/latest). On Windows, run `MVP-Setup.exe`. It doesn't need administrator rights, it lets you leave out the tools you don't want, and it comes with an uninstaller. The setup isn't code-signed yet, so SmartScreen may warn you when you first open it. If it does, choose **More info**, then **Run anyway**.

When a newer version comes out, a button for it appears in MVP's settings. Nothing is installed until you press it. Once the new version is in place, press Restart and MVP comes back with the clip you had open. If you still have 1.0.0, install the new version by hand once, because 1.0.0 doesn't have the button.

The Linux and macOS files came out after the Windows one and are slightly ahead of it. They let you choose the quality of a GIF, and when a recorder has written the same sound to two tracks, they play it once instead of with an echo. Windows gets both with the next release.

<details>
<summary>Installing on Linux</summary>

| Distribution | What MVP needs |
| --- | --- |
| Ubuntu, Debian and derivatives | `sudo apt install libmpv2 ffmpeg xdg-utils` |
| Fedora | [RPM Fusion](https://rpmfusion.org/Configuration), then `sudo dnf install --allowerasing mpv-libs ffmpeg xdg-utils` |
| Arch | `sudo pacman -S --needed mpv ffmpeg xdg-utils` |
| openSUSE | `sudo zypper install libmpv2 xdg-utils opi`, then `opi codecs` |

Fedora and openSUSE ship FFmpeg without the H.264 and H.265 encoders that trimming needs, which is why those two get it from RPM Fusion and Packman.

Then unpack MVP and run the installer, which installs it for your user only. To remove it later, run `./install.sh --uninstall`; your settings are kept.

```bash
tar xf MVP-1.0.1-linux-x86_64.tar.gz
cd MVP-1.0.1-linux-x86_64
./install.sh
```

You can't drag a clip out of the window on Linux, so use Copy instead. Encoding on the graphics card works with NVIDIA and Intel, but not with AMD.

</details>

<details>
<summary>Installing on macOS</summary>

Open the disk image and drag MVP to Applications. The app isn't notarised, so macOS refuses to open it the first time. Try it once, then go to System Settings, Privacy & Security, and choose **Open Anyway** beside MVP. After that it opens like any other app.

Use <kbd>⌘</kbd> wherever this page says <kbd>Ctrl</kbd>. Deleted clips go to the Trash. MVP can only show you what's in there once it has Full Disk Access, which you turn on in System Settings, Privacy & Security; without it, a click on the Trash opens it in Finder. To open every video with MVP, choose Set As Default in the settings.

The macOS version is new and has had far less testing than the other two, so please [report](https://github.com/AspectPlayedX/mvp/issues/new) anything that doesn't work.

</details>

## Features

### Finding clips

The start screen has two views. Recent shows the clips you recorded or watched last. The other shows one folder, grouped by day, and its search looks through the subfolders as well. Move the pointer across a clip to look through it without opening it.

Star a clip to keep it among your favourites, or drag it onto a folder to move it there. On Windows and macOS you can also drag it out of the window, into a folder or another program.

A deleted clip goes to the Recycle Bin. Until you close the player, <kbd>Ctrl</kbd> <kbd>Z</kbd> brings it back. You'll also find the Recycle Bin on the start screen, in front of the folders, and there you can play a deleted clip, restore it or delete it for good.

### Watching

The timeline shows how loud the clip is, so the loud moments are easy to spot. Stepping back frame by frame is as smooth as stepping forward.

A film picks up where you left it, with the same audio track and subtitles. Subtitle files that lie beside the film and share its name are loaded with it, and you can drop others on the window. Visual Options sets their font, size and colours, and shows the result on the line being spoken.

### Trimming

Press <kbd>T</kbd> where the clip should start, <kbd>T</kbd> again where it should end, then <kbd>Enter</kbd>. MVP copies the video as it is and re-encodes only a short piece at the edges, so that the new clip starts and ends where you marked. That works with H.264, H.265 and AV1. With any other video the new clip starts at the last keyframe before your mark, because a copy can only begin at a keyframe.

### Sending a clip

Fit For Discord gets a clip under 20, 50 or 100 MB. It works out which resolution and frame rate look best at that size, and shows you both before it starts.

If you'd rather send a link, upload the clip to Catbox, which keeps it for good, or to Litterbox, which deletes it after an hour, 12 hours, a day or three days. The link is copied for you. With the userhash of your Catbox account you can also delete an upload from the player.

<kbd>G</kbd> turns a clip, or the part you marked, into a GIF. Pick a resolution and a frame rate, and MVP tells you roughly how large the file will be before it makes one. GIF is in Export too: on Linux and macOS under Content, with a choice of quality, and on Windows among the formats.

### Editing

Merge joins several clips into one video. Vertical Crop cuts a 1080 × 1920 video out of a wide one, with a frame you slide into place. If your recordings have the game and the microphone on separate audio tracks, both tools leave them that way. Discord and phones only play the first track, though, so for a clip you want to send, choose One Track, which mixes them. Track Volume makes a single track louder or quieter, in the player and in everything you export.

Re-encode turns a clip, or the part you marked, into H.265, H.264, AV1 or VP9, on the graphics card if it can.

Any video you make from a clip can take its place. Replace Original gives the new file the clip's name and date and moves the old one to the Recycle Bin. Until you close the player, <kbd>Ctrl</kbd> <kbd>Z</kbd> undoes this too.

### Blur and upscaling

Motion blur is done by [Blur](https://github.com/f0e/blur), which you install separately. MVP has all of its options, and a preview that shows the video as it renders. CTT Upscale enlarges a clip so that YouTube gives it a higher bitrate.

### Appearance

Choose a glass or a solid look, and how see-through the glass is. With glass, the latest clip lights the start screen in its own colours. You can also change the size of the start screen and the menu, and the colour of the folders.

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

Hardly any. Only the short piece between the frame you marked and the next keyframe is encoded again, and in MKV files sometimes the last few frames. The rest is copied. If you'd rather have everything copied, turn off Exact Frame in the settings; the clip then starts at the keyframe before your mark.
</details>

<details>
<summary>Does it upload anything by itself?</summary>

No. A clip only leaves your computer when you choose Share and press Upload. When you open the settings, MVP does ask GitHub whether there's a newer version, but it sends nothing about your clips.
</details>

<details>
<summary>Which videos does it play?</summary>

Whatever mpv plays, and that includes MP4, MKV, MOV, AVI and WebM.
</details>

<details>
<summary>Does it decode on the graphics card?</summary>

Yes, if your card can. On Windows the decoded frames then stay on the card instead of being copied through memory, except with clips filmed upright on a phone. With AMD and Intel, keeping them there is new in 1.0.1 and hasn't been tried on a real card yet, so please [report](https://github.com/AspectPlayedX/mvp/issues/new) anything that looks wrong.
</details>

<details>
<summary>How much memory does it need?</summary>

Version 1.0.1 takes about 100 MB on the start screen just after opening, and about 340 MB while a 1440p clip plays at 60 FPS. Version 1.0.0 took about 400 and 930 MB. All of this was measured on Windows with an RTX 5070.
</details>

<details>
<summary>Can I have just the player?</summary>

Yes. Choose Player Only in the Windows setup. You then get MVP without FFmpeg, which saves about 200 MB, and without trimming or any other tool except Track Volume. The timeline won't show how loud the clip is either. If you only want to lose a tool or two, leave them out in the setup, or later in the settings.
</details>

## Build from source

<details>
<summary>Requirements and commands</summary>

You need [Rust](https://rustup.rs) and Git. Everything is in [`next/`](next): the player, the recoder that works on the clips, and the setup program. The [website](https://mvp-player.pages.dev) is in [`site/`](site).

**Windows.** You also need `libmpv-2.dll`, from the `mpv-dev-x86_64` archive of an [mpv build](https://github.com/shinchiro/mpv-winbuild-cmake/releases), and `ffmpeg.exe` and `ffprobe.exe` on the PATH. For the setup program, `libGLESv2.dll` too: the [full guide](next/README.md#angle) says where to get it and what it does.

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

If you find a bug or something's missing, open an [issue](https://github.com/AspectPlayedX/mvp/issues/new). For a clip that won't play or cut, say what you recorded it with.

## Credits

Made by [shujaly](https://github.com/shujaly) and [AspectPlayedX](https://github.com/AspectPlayedX).

<details>
<summary>Third-party projects</summary>

- [mpv](https://mpv.io) plays the videos, and [FFmpeg](https://ffmpeg.org) cuts and encodes them.
- The window is drawn with [egui](https://github.com/emilk/egui), on Windows through [ANGLE](https://chromium.googlesource.com/angle/angle).
- Motion blur is rendered by [Blur](https://github.com/f0e/blur).
- CTT Upscale follows the [upscaler](https://ctt.cx/video/ffmpeg/upscaling/) of Couleur Tweak Tips and can use [FSRCNNX](https://github.com/igv/FSRCNN-TensorFlow).
- Uploads go to [Catbox](https://catbox.moe) and [Litterbox](https://litterbox.catbox.moe).
- [`licences.txt`](next/scripts/licences.txt), which comes with every download, has the licences of everything that is built in.

</details>

## Licence

MVP is free software under the [GNU General Public License, version 3](LICENSE): use it, change it and pass it on. If you pass on a changed version, you have to share its source under the same licence. There is no warranty.

MVP is an independent project and isn't affiliated with Discord, YouTube or any other service named here.
