# frame-lite

Plays video wallpapers behind the desktop icons, using as little CPU and RAM as possible.
A replacement for Wallpaper Engine if all you want is your video wallpaper. One file, 0.4 MB.

## Usage

Download `frame-lite.exe` from the [latest release](https://github.com/StrongeGurke/frame-lite/releases/latest),
start it and pick a wallpaper from the tray icon. The list shows all video wallpapers from your Steam
Workshop; "Open video file…" takes any other file. Pause, "Start with Windows" and Quit are there too.

The program is not code-signed, so Windows SmartScreen may warn about it.

| Command | Effect |
| --- | --- |
| `frame-lite.exe "<video or Workshop folder>"` | Set the wallpaper, even while frame-lite is running |
| `frame-lite.exe --status` | State and last error |
| `frame-lite.exe --quit` | Quit |

The first time you use a video, it is prepared for a few seconds. The original is left untouched. The
prepared version is stored in `%LOCALAPPDATA%\frame-lite\cache` (up to 1 GB, the oldest go first) and
can be deleted at any time.

## Measurements

Windows 11, Ryzen 7 7800X3D, RTX 5060 Ti, 3× 1080p, the same 4K 24 FPS video on all monitors
(`tools/measure.ps1`, December 25, 2026):

| | frame-lite | frame-rust 3.3 |
| --- | ---: | ---: |
| CPU, visible | 0.04 % | 0.60 % |
| RAM (Task Manager), visible | 10 MB | 86–548 MB |
| Committed memory | 101 MB | 635–1,313 MB |
| Graphics memory | 114 MB | 1,380 MB |
| Threads | 13–18 | 117–125 |
| CPU, desktop covered | 0.001 % | 0.012 % |
| RAM, desktop covered | 2 MB | 19 MB |

frame-rust does far more: scenes, web wallpapers, sound, a library with a user interface. Its higher
memory figures include that interface. The CPU figures cover the process itself, not the share of the
Windows compositor (DWM).

## Why it needs so little

- Videos are converted once, to monitor size and at most 30 FPS.
- The GPU decodes. All monitors share one picture.
- The process wakes about four times per second and hands Windows six frames with timestamps.
- When nobody can see the desktop, everything stops; after 5 seconds the GPU is released too.

## Limits

- Videos only. Scene, web and application wallpapers are not supported.
- No sound. All monitors show the same wallpaper.
- Requires Windows 11 and a graphics card with an H.264 decoder.

## Building

Only needs [rustup](https://rustup.rs), no Visual Studio:

```powershell
cargo build --release
```

## License

GPL-3.0-only. Embedding behind the desktop icons follows
[frame-rust](https://github.com/aliumutidiz/frame-rust) (GPL-3.0-only).
