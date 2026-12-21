# Mpv (working name)

A minimal, lightweight video player for Windows, built in Rust on libmpv and egui.

- `player/` – the player window: video only, controls fade in on mouse movement
- `recoder/` – batch re-encoder (H.265 / H.264 / AV1 / VP9), ported from shujaly's Recoder

## Running

The player needs `libmpv-2.dll` next to the exe. Get it from an mpv dev build
(e.g. the `mpv-dev-x86_64` archive from shinchiro's mpv-winbuild-cmake releases) and copy it into `target/debug/`.

```powershell
cargo run -p player -- "C:\path\to\video.mp4"
```

Shortcuts: Space/K play-pause, ←/→ seek 5 s, ↑/↓ or mouse wheel volume, M mute, F/Enter/double-click fullscreen, Esc leave fullscreen, O open a file. Drag a file onto the window to play it. One window at a time: opening another file plays it there.

## Tests

```powershell
cargo test
```

The recoder's end-to-end test needs an ffmpeg: set `RECODER_TEST_FFMPEG_DIR` to a folder with `ffmpeg.exe` and `ffprobe.exe`, or have one on the PATH. Without it, the test is skipped.
