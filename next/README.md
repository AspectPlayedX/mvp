# Mvp: the full guide

What [Mvp](../README.md) does, and how to work on it. Installing it replaces the first version, and Mvp Next, as this one used to be called. It takes over the settings and list of uploads of either.

- `player/` – the window: libmpv for the picture, egui for everything on it
- `recoder/` – cutting, merging, cropping, re-encoding, blurring, upscaling, fitting to a size and measuring loudness with ffmpeg; grew out of Mvp's port of shujaly's Recoder

## Running

`libmpv-2.dll` goes next to the exe (see [Mvp](../README.md#build-from-source)). Cutting, sharing and the loudness in the seek bar need `ffmpeg.exe` and `ffprobe.exe`, next to the exe or on the PATH.

```powershell
cd next
cargo run --release -p player -- "C:\path\to\video.mp4"
```

To install the release build, with its own entry in the Start menu and under Default apps:

```powershell
.\scripts\install.ps1
```

`-Update` only replaces the files, `-Uninstall` takes everything back.

`scripts/pack.ps1 -Ffmpeg <folder>` makes `Mvp-Setup.exe`: one file with the player, libmpv and ffmpeg in it. Its window is `installer/`, in the player's own look; what it does to Windows is done by the same `install.ps1`. A shared build of ffmpeg makes it much smaller.

## Linux

Needs a system as new as Ubuntu 24.04 with X11 or Wayland, libmpv 2 (mpv 0.37 or newer) and, for cutting, sharing and the loudness in the seek bar, ffmpeg. `install.sh` says what is missing and how to get it.

```sh
sudo apt install build-essential pkg-config libmpv-dev libssl-dev
cd next
cargo build --release -p player
./scripts/install.sh
```

It installs for the current user only, under `~/.local`; `--uninstall` takes everything back. `Set As Default` is in the settings.

What differs from Windows:

- Settings are in `~/.config/mvp`, deleted clips go to the desktop's trash.
- Clips can be dragged onto folders inside the player, but not out of the window: use Copy instead.
- On a Wayland desktop it runs through XWayland. Only where that would be blurry, on an enlarged screen, does it use Wayland itself, which has no dropping of files on the window and no `Always On Top`.
- Encoding on the graphics card works with NVIDIA and Intel, not with AMD.

## Shortcuts

| Playback | | Trim | |
|---|---|---|---|
| Play or pause | Space, K | Mark start, then end | T |
| Seek, hold to glide | ← → | Set start or end | I, O |
| Start or end | Ctrl+← →, Home, End | Go to start or end | Ctrl+← → |
| Previous or next clip | Ctrl+← → twice | Cut | Enter |
| Frame by frame | , . | Cut and copy | Ctrl+C |
| Slower or faster | J, L | Export | E |

| Clip | | Sound and view | |
|---|---|---|---|
| Open | O | Volume | ↑ ↓, wheel |
| Previous or next | Page Up, Page Down, side buttons | Mute | M |
| Newest | N | Audio track | A |
| Copy file | Ctrl+C | Subtitles | S |
| Copy frame | Ctrl+Shift+C | Fullscreen | F, F11, Enter, double-click |
| Rename | F2, double-click on its name | Shortcuts | F1 |
| Favourite | B | Back | Esc |
| Recycle | Delete | | |
| Undo | Ctrl+Z | | |

| Start screen | |
|---|---|
| Move | Arrows, WASD |
| Play | Enter |
| Select | Shift+Arrows, Ctrl+click, Shift+click |
| Select all | Ctrl+A |
| Search | Ctrl+F |

Frames go by as smoothly backwards as forwards: the pictures before the one that is shown are kept in the graphics card's memory.

Right-click for everything else. The settings are at the end of that menu, and behind the icon at the top right of the start screen. They have the menu's size, and whether it grows and shrinks with the window. The arrow at the top left leads back to the start screen, the clip's name opens a list of the clips beside it. A right-click on a clip in that list, or on the start screen, opens the menu of that clip. The top strip moves the window, and a video, a folder or subtitles can be dropped on it.

## Start screen

**Recent** shows the clips of all folders in use, those recorded or watched last first. **Directory** shows one directory, the Videos folder unless another one is chosen with `Select Directory`: its folders, which open with a click, and its clips. Backspace and the mouse's back button lead up. A search goes into the folders as well. The star shows all favourites, whichever folder they are in.

Previous and next go by when clips were made, so that the one after a clip is the one recorded after it. A series goes by its names, and so does everything while the directory is sorted by name. After a clip was recycled, the one before it plays; the recycled one is no favourite any more, unless it is brought back.

Clips can be dragged onto a folder, which moves them there, or out of the window, which copies them: into a chat, an editor or onto the desktop. A name that is taken is never overwritten, and Ctrl+Z brings a moved clip back.

A right-click on a folder hides it, with its clips, in this player only. A right-click beside the folders creates a new one, or shows the hidden ones: dimmed, with a crossed-out icon.

## Merge, vertical crop and track volume

- **Merge** makes one video of several clips: of those selected on the start screen, or of whatever `Add To Merge` has collected, which while trimming is the selection. The largest clip sets the size, the fastest the frame rate.
- **Vertical Crop** makes a 1080 × 1920 video of the part of the picture inside the frame. The clip plays in the dialog, with its own timeline and volume.
- **Track Volume**, under Audio, sets how loud each audio track is, from 0 to 200%. It is heard at once, applies to everything made of the clip, and lasts until the player is closed.

## Watching

- A clip that was left paused goes on from there. One that was left playing, or watched to its end, begins anew.
- A film opens with the audio track of its original language, if the file says which that is.
- An audio track or subtitles chosen by hand are remembered for that film or clip, a subtitle file that was dropped on it included. The next film goes by the last choice: the same language for both, subtitles in another language where that is missing, and none once they were turned off.
- **Visual Options**, under Subtitles, sets how subtitles look: font, size, colours, outline, shadow, background, position and spacing. Subtitles that are pictures (Blu-ray, DVD) keep their look.

## Blur and CTT upscale

Both are in the right-click menu, next to Fit For Discord, Share and Re-encode. While trimming, the entries with a yellow outline work on the selection only.

- **Blur** has all options of [Blur](https://github.com/f0e/blur), with a preview, which follows the render while the dialog is open. Once that is closed, `Show` beside the progress opens it again. It renders with Blur as installed (`Get Blur` opens its download page). Configs can be pasted, copied and saved as presets: one `.cfg` each in `%APPDATA%\Mvp\blur`, readable by Blur itself.
- **CTT Upscale** does what the upscaler of [Couleur Tweak Tips](https://ctt.cx/video/ffmpeg/upscaling/) does, for a higher bitrate on YouTube. FSRCNNX needs a shader, which the dialog downloads from [its GitHub page](https://github.com/igv/FSRCNN-TensorFlow).

## Leaving things out

The setup program asks how much of Mvp is wanted: **Everything**; **Choose**, to leave out Fit For Discord, Blur, CTT Upscale, Vertical Crop, Share, Re-encode, Merge or Track Volume; or **Player Only**, which has none of them but Track Volume, no trimming and no Copy Frame, and comes without ffmpeg, some 200 MB less.

What is left out is in no menu and has no key. The same list is under `Features` in the settings, so any of it can be brought back; from Player Only it takes the setup program, for ffmpeg. The choice is the line `without=` in `settings.txt`, and `mvp.exe --without blur,fit` writes it down.

## Tests

```powershell
cargo test
```

On Windows the player's tests need `libmpv-2.dll` in `target\debug` as well, or they don't start. Every push runs all of them on Windows and Linux, see [`test.yml`](../.github/workflows/test.yml).

Those that need the real thing are skipped without it: `RECODER_TEST_FFMPEG_DIR` names a folder with `ffmpeg.exe` and `ffprobe.exe`, `MVP_TEST_CLIP` a video with sound for the ones that start libmpv.

`cargo build --features robot` makes a silent player that plays a script of clicks and keys and photographs itself: see `player/src/app/robot.rs`.
