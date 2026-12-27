# MVP: the full guide

What [MVP](../README.md) does, and how to work on it. Installing it replaces the first version, and Mvp Next, as this one used to be called. It takes over the settings and list of uploads of either.

- `player/` – the window: libmpv for the picture, egui for everything on it
- `egl/` – a small DLL between the player and ANGLE, see below; `glutin-winit/` is somebody else's crate with one switch of ours
- `recoder/` – cutting, merging, cropping, re-encoding, blurring, upscaling, making GIFs, fitting to a size and measuring loudness with ffmpeg; grew out of MVP's port of shujaly's Recoder

## Running

`libmpv-2.dll` goes next to the exe (see [MVP](../README.md#build-from-source)). Cutting, sharing and the loudness in the seek bar need `ffmpeg.exe` and `ffprobe.exe`, next to the exe or on the PATH.

```powershell
cd next
cargo run --release -p player -- "C:\path\to\video.mp4"
```

### ANGLE

With two more DLLs next to the exe the player draws through ANGLE, which is OpenGL ES on top of Direct3D 11. Then pictures that Windows' decoder makes stay on the graphics card, whoever made that; without ANGLE this only works with NVIDIA, and AMD and Intel copy every picture through the processor's memory. It also needs less than half of the memory with most clips. Where a DLL is missing, or ANGLE doesn't start, the player draws with the graphics card's own OpenGL, as it did before.

- `libEGL.dll` is ours: `cargo build --release -p egl`. ANGLE's own works too, but mpv doesn't find the way to share pictures through it.
- `libGLESv2.dll` is ANGLE itself. Electron ships it, up to version 43; newer ones have it inside their exe. `d3dcompiler_47.dll`, which it needs, is part of Windows.

```powershell
curl.exe -LO https://github.com/electron/electron/releases/download/v43.10.1/electron-v43.10.1-win32-x64.zip
Get-FileHash electron-v43.10.1-win32-x64.zip     # as in SHASUMS256.txt on the same page
tar -xf electron-v43.10.1-win32-x64.zip -C target\release libGLESv2.dll
```

mpv says in its log which way it went: `Using hardware decoding (d3d11va)` is without a copy, `d3d11va-copy` is with one. Clips that are turned for showing, as phones film them, are always copied: handed over as they are, mpv shows them off their place.

### Installing

To install the release build, with its own entry in the Start menu and under Default apps:

```powershell
.\scripts\install.ps1
```

`-Update` leaves the page for the default player closed, `-Uninstall` takes everything back.

`scripts/pack.ps1 -Ffmpeg <folder>` makes `MVP-Setup.exe`: one file with the player, libmpv, ANGLE and ffmpeg in it. `libmpv-2.dll` and `libGLESv2.dll` have to be in `target\release`. Its window is `installer/`, in the player's own look; what it does to Windows is done by the same `install.ps1`. A shared build of ffmpeg makes it much smaller.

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

## macOS

Needs Apple silicon and macOS 15 or newer. It is new, and has been tried far less than the others.

```sh
brew install mpv ffmpeg-full
cd next
cargo build --release -p player
```

`scripts/pack-mac.sh` makes the disk image, with the player, libmpv, ffmpeg and all their libraries in one app. `.github/workflows/release.yml`, which is started by hand, does the same on GitHub and tries the result.

What differs from Windows:

- <kbd>⌘</kbd> takes the place of Ctrl, and ⌘⌫ recycles a clip as well.
- Settings are in `~/Library/Application Support/MVP`, deleted clips go to the Trash. Where they were is noted in `recycled.txt` there, as macOS doesn't tell.
- The menu bar has what is done most: opening, the open clip's file, `Export As GIF`, `Undo`, playback, settings and shortcuts.
- The media keys, headphones and Control Center play, pause and change clips.
- The icon in the Dock shows how far an export is, and `!` when it failed.
- `Choose Folder` is what `Select Directory` is elsewhere, and `Show In Finder` what `Show In Folder` is.
- `Set As Default` works once MVP is in Applications.
- H.264 and H.265 are encoded by the Mac's own encoder when `GPU` is chosen.

### Working on the Mac code

What only the Mac needs is in `player/src/mac`; `main.rs` puts these files in the place of Windows' own, so what is `pub` in them has to keep its name.

| File | What it does |
|---|---|
| `native.rs` | The window, its three buttons, keeping the Mac awake, the user's preferences |
| `menu_bar.rs` | The menus, and which of their items can be chosen |
| `media.rs` | Media keys, and what Control Center shows |
| `dock.rs` | Progress on the icon in the Dock |
| `drag.rs` | Files dragged in and out |
| `screens.rs` | Where screens are, and what the menu bar and the Dock leave of them |
| `instance.rs` | One player at a time, files from Finder, quitting |
| `shell.rs` | Clipboard, Finder, links, `Set As Default` |
| `trash_bin.rs` | To the Trash and back, what is in it, and deleting for good |
| `fonts.rs` | The system's fonts |

Worth knowing before changing them:

- AppKit may only be called on the main thread, which is where the interface runs.
- The window's buttons are made nearly invisible, not hidden: ⌘W and ⌘M press them.
- winit's application delegate knows nothing of files, so it is given a class of ours, made from its own. AppKit looks at what a delegate can do only when it is set, so it is set again.
- Files dragged out of the window and back look to winit like files from another program. `drag.rs` takes them away from it, until a moment after they are let go of: the last events come late.
- macOS keeps the release of the button to itself when a drag begins, so the interface is given one.
- AppKit's own progress bar doesn't move in the Dock, so `dock.rs` draws one.
- Space, M and other keys without ⌘ are not in the menus: as shortcuts there they couldn't be typed into a name any more.
- macOS may keep a program from reading the Trash, even what it put there. Such a clip is kept open, so that Undo can bring it back. Finder can't empty the Trash of it meanwhile, so at most 48 are.
- A disk without clones, such as exFAT, gets a whole copy on the way back.
- `scripts/pack-mac.sh` has to run in bash 3.2, which comes with macOS. The types of video in it and in `shell.rs` belong together; a test compares them.
- `scripts/try-mac.sh` puts clips into Movies and writes settings, so it only runs on a machine that is thrown away afterwards.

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
| Export as GIF | G | Shortcuts | F1 |
| Rename | F2, double-click on its name | Back | Esc |
| Favourite | B | | |
| Recycle | Delete | | |
| Restore, from the Recycle Bin | R | | |
| Undo | Ctrl+Z | | |

| Start screen | |
|---|---|
| Move, the title bar included | Arrows, WASD |
| A page up or down | Page Up, Page Down |
| First or last | Home, End |
| Play | Enter |
| Select | Shift+Arrows, Ctrl+click, Shift+click |
| Select all | Ctrl+A |
| Search | Ctrl+F |

Frames go by as smoothly backwards as forwards: the pictures before the one that is shown are kept in the graphics card's memory.

Right-click for everything else. The settings are at the end of that menu, and behind the icon at the top right of the start screen. They have the size of the start screen, whether the latest clips are larger than the others there, the size and the colour of its folders, the size of the menu, whether that grows and shrinks with the window, and whether it has icons. The arrow at the top left leads back to the start screen, the clip's name opens a list of the clips beside it. A right-click on a clip in that list, or on the start screen, opens the menu of that clip. The top strip moves the window, and a video, a folder or subtitles can be dropped on it. On Windows, the preview over the taskbar button has buttons for the previous clip, play or pause, and the next one.

## Start screen

It shows one directory under its own name, the Videos folder unless another one is chosen with `Select Directory`: its folders, which open with a click and show the newest clips in them, and its clips. Backspace and the mouse's back button lead up. **Recent** beside it, which can be turned off in the settings, shows the clips of all folders in use, those recorded or watched last first. The star shows all favourites, whichever folder they are in. With the glass look, the latest clip of the open folder lights the page; `Transparency` in the settings says how much, and how see-through menus and dialogs are.

Clips are grouped by day. A recording is titled by its time, its file name shows when the pointer stays on it, and a search finds both, in the folders as well. Sorted by name, clips go by their file names, as they always do in the list of clips and in the title strip. Moving the pointer across a clip looks through it.

Previous and next go by when clips were made, so that the one after a clip is the one recorded after it. A series goes by its names, and so does everything while the directory is sorted by name. After a clip was recycled, the one before it plays; the recycled one is no favourite any more, unless it is brought back.

Clips can be dragged onto a folder, which moves them there, or out of the window, which copies them: into a chat, an editor or onto the desktop. A name that is taken is never overwritten, and Ctrl+Z brings a moved clip back.

A right-click on a folder hides it, with its clips, in this player only. A right-click beside the folders creates a new one, or shows the hidden ones: dimmed and closed.

### Recycle Bin

Before the folders of the chosen directory is the Recycle Bin, or the Trash on Linux and macOS. It shows the videos that were deleted, from whichever disk and by whatever program, under the days on which that was, with their names and the folders they were in. A GIF that doesn't move isn't among them, nor is a file that only ends like a video, such as a program's `index.ts`. They can be looked through and played; to cut, copy or rename one, restore it first.

- **Restore**, or R, puts clips back where they were, also while one plays. A folder that is gone is made again, and a clip whose name is taken gets a number.
- **Delete** deletes clips for good, and `Empty` all that are listed. Both ask first. Any other file in the bin stays, and so does a folder that was deleted as a whole.
- Clips dropped on it are recycled, as with Delete anywhere else.
- macOS only lets MVP look into the Trash once it has Full Disk Access, in System Settings, Privacy & Security. Until then a click opens the Trash in Finder.
- On Linux the trash of network drives isn't shown.

## Merge, vertical crop, GIF and track volume

- **Merge** makes one video of several clips: of those selected on the start screen, or of whatever `Add To Merge` has collected, which while trimming is the selection. The largest clip sets the size, the fastest the frame rate.
- **Vertical Crop** makes a 1080 × 1920 video of the part of the picture inside the frame. The clip plays in the dialog, with its own timeline and volume.
- **GIF** is one of the choices under `Content` in `Export`, for a selection. Without one, G makes a GIF of the whole clip. It plays over and over and has no sound. You choose its quality, resolution and frame rate, and MVP says beforehand about how large the file will be, measured on a few frames of the clip. In a short clip where something only happens now and then, such as a screen recording, that number is grey until MVP has looked at all of it.
  - `Low` has 64 colours, and came to between 0.55 and 0.66 times the size of `Medium` in our tests. `High` has as many colours as `Medium`, 256, but blends them more finely, and took 1.2 to 2.5 times as much.
  - `Auto` is 480p at 20 FPS, or what the clip has if that is less.
  - In 1.0.1 for Windows, GIF is among the formats and in the right-click menu instead, and has no choice of quality.
- Some recorders write the same sound on two tracks, a moment apart or at another speed, which echoes when both play. The second one is left out of `All` as soon as the clip has been read, and can still be chosen under Audio. One that has more on it, such as your voice, stays. For a clip you haven't opened yet, or one over 3 GB, MVP doesn't know, so what it makes of one has all tracks. 1.0.1 for Windows doesn't do any of this yet: `All` plays both there.
- **Track Volume**, under Audio, sets how loud each audio track is, from 0 to 200%. It is heard at once, applies to everything made of the clip, and lasts until the player is closed.

## Watching

- A film (five minutes or longer) goes on from where it was left, playing or paused. The place is saved every two seconds while it is open.
- A shorter clip that was left paused goes on from there. One that was left playing begins anew, and so does anything watched to its end.
- A film opens with the audio track of its original language, if the file says which that is.
- Subtitle files that lie beside a film under its name are shown with it. Others are added with **Add File**, under Subtitles, or by dropping them on the player, also together with the film: SRT, ASS, SSA, VTT, SUB, IDX, SUP, SMI, LRC, SCC and MKS.
- An audio track or subtitles chosen by hand are remembered for that film or clip, a subtitle file that was added to it included. The next film goes by the last choice: the same language for both, subtitles in another language where that is missing, and none once they were turned off.
- **Visual Options**, under Subtitles, sets how subtitles look: font, size, colours, outline, shadow, background, position and spacing. The film stands still meanwhile, with what is being said in that moment. Subtitles that are pictures (Blu-ray, DVD) keep their look.

## Blur and CTT upscale

Both are in the right-click menu, next to Fit For Discord, Share and Re-encode. While trimming, the entries with a yellow outline work on the selection only.

- **Blur** has all options of [Blur](https://github.com/f0e/blur), with a preview, which follows the render while the dialog is open. Once that is closed, `Show` beside the progress opens it again. It renders with Blur as installed (`Get Blur` opens its download page). Configs can be pasted, copied and saved as presets: one `.cfg` each in `%APPDATA%\MVP\blur`, readable by Blur itself.
- **CTT Upscale** does what the upscaler of [Couleur Tweak Tips](https://ctt.cx/video/ffmpeg/upscaling/) does, for a higher bitrate on YouTube. FSRCNNX needs a shader, which the dialog downloads from [its GitHub page](https://github.com/igv/FSRCNN-TensorFlow).

## Replacing the original

Whatever makes a file out of a clip (Fit For Discord, Blur, CTT Upscale, Vertical Crop, Re-encode) offers `Replace Original` when it is done, and `Replace Originals` after a merge or a fit of several. The new file gets the clip's place, name and date, and the original goes to the Recycle Bin. For all but Blur and Merge it can also be chosen beforehand, under `Output`. If something else still needs the clip, that is done first.

`Undo` beside that message, or Ctrl+Z, takes it back until the player is closed: the original returns from the Recycle Bin to its place, and the new file to where it was before. One that was only made to take that place goes to the Recycle Bin instead. Several clips that were replaced together come back together.

Vertical Crop and Merge keep the audio tracks of a recording apart, the game and the microphone for example, also those that aren't heard at the moment. With `One Track` under `Audio` they mix what is heard into one. Discord and phones play only the first track, so choose that for a clip you want to send. Of a film only the language that is heard goes in. Fit For Discord always makes one track, because each of them takes from the size, and says so before that replaces a clip.

## Leaving things out

The setup program asks how much of MVP is wanted: **Everything**, or **Player Only**, which has no tools but Track Volume, no trimming and no Copy Frame, and comes without ffmpeg, some 200 MB less. A click on a tool's name leaves it out or brings it back.

What is left out is in no menu and has no key. The same list is under `Features` in the settings, so any of it can be brought back; from Player Only it takes the setup program, for ffmpeg. The choice is the line `without=` in `settings.txt`, and `mvp.exe --without blur,fit` writes it down.

## Updates

When its settings are opened, an installed MVP asks GitHub for the [latest release](https://github.com/AspectPlayedX/mvp/releases/latest), once an hour at most, and again after a failure. If that is newer, a button beside the title says so: `Update To 1.1.0`. A click on it downloads that version and puts it in the place of this one, also while the settings are closed, and `Restart` comes back with the clip that was open. `Update Failed` has the reason as its tip, and another click tries again. Nothing shows up anywhere else, and nothing is installed without a click.

Closing MVP gives a download up. Once files are being exchanged, it waits for that to end.

- **Windows** runs the new `MVP-Setup.exe --update`, which has no window and keeps the choice of tools. All new files are there before the first one is exchanged, and if one can't be, the others go back. What the open player was using is deleted after the next start.
- **Linux** runs the `install.sh` in the download, which says what is missing. Until then the download is in `~/.cache/mvp`.
- **macOS** checks that the app in the disk image is undamaged and made for this macOS, then swaps the two. The user has to be allowed to write to the folder MVP is in.

A download comes by HTTPS and has to have the SHA-256 that GitHub names for it. A player that was only built, or installed on Windows without the setup program, doesn't ask.

For a release to be found:

- its tag is the version in `player/Cargo.toml`, such as `1.1.0`, higher than the one before, and it is neither a draft nor a pre-release. With another tag it would be offered again and again: `pack.ps1` and the workflow say which one it needs
- its files end in `MVP-Setup.exe`, `linux-x86_64.tar.gz` and `macOS-arm64.dmg`; capitals don't matter
- on macOS the app is called `MVP.app` and keeps the identifier `com.mvp.player`
- the repository keeps its name and its owner: installed players look nowhere else

The files aren't signed by a known developer: whoever can publish a release here can update every player.

## Tests

```powershell
cargo test
```

On Windows the player's tests need `libmpv-2.dll` in `target\debug` as well, or they don't start. Every push runs all of them on Windows and Linux, see [`test.yml`](../.github/workflows/test.yml).

Those that need the real thing are skipped without it: `RECODER_TEST_FFMPEG_DIR` names a folder with `ffmpeg.exe` and `ffprobe.exe`, `MVP_TEST_CLIP` a video with sound for the ones that start libmpv.

`cargo build --features robot` makes a silent player that plays a script of clicks and keys and photographs itself: see `player/src/app/robot.rs`. It never asks GitHub for updates, but `MVP_RELEASES=http://127.0.0.1:8000` names a stand-in for it: see `player/src/update.rs`.
