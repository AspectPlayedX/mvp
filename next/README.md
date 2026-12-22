# Mvp Next

A clone of [Mvp](../README.md), rebuilt to look, run and feel better. It has its own exe, settings and single window, so both can be used side by side. On its first start it takes over Mvp's settings and list of uploads.

- `player/` – the window: libmpv for the picture, egui for everything on it
- `recoder/` – cutting, re-encoding, fitting to a size and measuring loudness with ffmpeg; grew out of Mvp's port of shujaly's Recoder

## Running

`libmpv-2.dll` goes next to the exe (see [Mvp](../README.md#running)). Cutting, sharing and the loudness in the seek bar need `ffmpeg.exe` and `ffprobe.exe`, next to the exe or on the PATH.

```powershell
cd next
cargo run --release -p player -- "C:\path\to\video.mp4"
```

To install the release build, with its own entry in the Start menu and under Default apps:

```powershell
.\scripts\install.ps1
```

`-Update` only replaces the files, `-Uninstall` takes everything back.

## Shortcuts

| Playback | | Trim | |
|---|---|---|---|
| Play or pause | Space, K | Mark start, then end | T |
| Seek, hold to glide | ← → | Set start or end | I, O |
| Start or end | Home, End | Go to start or end | Shift+← → |
| Frame by frame | , . | Cut | Enter |
| Slower or faster | J, L | Cut and copy | Ctrl+C |
| Loud moments | Ctrl+← → | Export | E |

| Clip | | Sound and view | |
|---|---|---|---|
| Open | O | Volume | ↑ ↓, wheel |
| Previous or next | Page Up, Page Down, side buttons | Mute | M |
| Newest | N | Audio track | A |
| Copy file | Ctrl+C | Subtitles | S |
| Copy frame | Ctrl+Shift+C | Fullscreen | F, F11, Enter, double-click |
| Recycle | Delete | Shortcuts | F1 |
| Undo | Ctrl+Z | Back | Esc |

Right-click for everything else. The top strip moves the window, and a video, a folder or subtitles can be dropped on it.

## Tests

```powershell
cargo test
```

Those that need the real thing are skipped without it: `RECODER_TEST_FFMPEG_DIR` names a folder with `ffmpeg.exe` and `ffprobe.exe`, `MVP_TEST_CLIP` a video with sound for the ones that start libmpv.

`cargo build --features robot` makes a silent player that plays a script of clicks and keys and photographs itself: see `player/src/app/robot.rs`.
