# Mvp Next

A clone of [Mvp](../README.md), rebuilt to look, run and feel better. It has its own exe, settings and single window, so both can be used side by side. On its first start it takes over Mvp's settings and list of uploads.

- `player/` – the window: libmpv for the picture, egui for everything on it
- `recoder/` – cutting, re-encoding, blurring, upscaling, fitting to a size and measuring loudness with ffmpeg; grew out of Mvp's port of shujaly's Recoder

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
| Start or end | Ctrl+← →, Home, End | Go to start or end | Ctrl+← → |
| Frame by frame | , . | Cut | Enter |
| Slower or faster | J, L | Cut and copy | Ctrl+C |
| | | Export | E |

| Clip | | Sound and view | |
|---|---|---|---|
| Open | O | Volume | ↑ ↓, wheel |
| Previous or next | Page Up, Page Down, side buttons | Mute | M |
| Newest | N | Audio track | A |
| Copy file | Ctrl+C | Subtitles | S |
| Copy frame | Ctrl+Shift+C | Fullscreen | F, F11, Enter, double-click |
| Recycle | Delete | Shortcuts | F1 |
| Undo | Ctrl+Z | Back | Esc |

Right-click for everything else. The arrow at the top left leads back to the start screen, the clip's name opens a list of the clips beside it. A right-click on a clip in that list, or on the start screen, opens the menu of that clip. The top strip moves the window, and a video, a folder or subtitles can be dropped on it.

## Start screen

**Recent** shows the newest clips of all folders in use. **Directory** shows one directory, the Videos folder unless another one is chosen with `Select directory`: its folders, which open with a click, and its clips. Backspace and the mouse's back button lead up.

## Blur and CTT upscale

Both are in the right-click menu, next to Fit for Discord, Share and Re-encode. While trimming, the entries with a yellow outline work on the selection only.

- **Blur** has all options of [Blur](https://github.com/f0e/blur), with a preview, and renders with Blur as installed (`Get Blur` opens its download page). Configs can be pasted, copied and saved as presets: one `.cfg` each in `%APPDATA%\Mvp Next\blur`, readable by Blur itself.
- **CTT upscale** does what the upscaler of [Couleur Tweak Tips](https://ctt.cx/video/ffmpeg/upscaling/) does, for a higher bitrate on YouTube. FSRCNNX needs a shader, which the dialog downloads from [its GitHub page](https://github.com/igv/FSRCNN-TensorFlow).

## Tests

```powershell
cargo test
```

Those that need the real thing are skipped without it: `RECODER_TEST_FFMPEG_DIR` names a folder with `ffmpeg.exe` and `ffprobe.exe`, `MVP_TEST_CLIP` a video with sound for the ones that start libmpv.

`cargo build --features robot` makes a silent player that plays a script of clicks and keys and photographs itself: see `player/src/app/robot.rs`.
