# FrameLite

Plays video wallpapers behind the desktop icons, using as little CPU and RAM as possible.
A replacement for Wallpaper Engine if all you want is your video wallpaper. One file, 0.5 MB.

## Install

1. **[Download frame-lite-setup.exe](https://github.com/StrongeGurke/FrameLite/releases/latest/download/frame-lite-setup.exe)** and open it.
2. Choose a wallpaper: one of your Wallpaper Engine videos or any video file.
3. Click Install. A few seconds later it is playing.

No administrator rights needed. The program is not code-signed, so Windows may show "Windows protected
your PC". In that case click **More info**, then **Run anyway**.

**Update:** happens by itself, see [Updates](#updates). Version 0.3.1 and older cannot do that yet:
download and open the new setup once; your settings are kept.
**Uninstall:** Windows Settings → Apps → Installed apps → FrameLite. Nothing is left behind.

## Use

Click the orange icon next to the clock (Windows may hide it behind the small ^ arrow) or open
FrameLite from the Start menu (up to version 0.3.0 it is listed there as "frame-lite"). There you can
change the wallpaper, pause it, switch "Start with Windows" on or off, choose between dark and light
mode, look for updates, and quit. Dark mode is the default.

For scripts, `%LOCALAPPDATA%\Programs\frame-lite\frame-lite.exe` also understands:

| Command | Effect |
| --- | --- |
| `frame-lite.exe "<video or Workshop folder>"` | Set the wallpaper, even while FrameLite is running |
| `frame-lite.exe --status` | State and last error |
| `frame-lite.exe --check-for-updates` | Look for a new version and ask before installing it |
| `frame-lite.exe --quit` | Quit |
| `frame-lite.exe --uninstall --quiet` | Uninstall without asking |

The first time you use a video, it is prepared for a few seconds. The original is left untouched. The
prepared version is stored in `%LOCALAPPDATA%\frame-lite\cache` (up to 1 GB, the oldest go first) and
can be deleted at any time.

## Updates

FrameLite looks for a new version one minute after it starts and then every six hours, and installs it
by itself. The wallpaper restarts for a moment; settings and pause are kept. To decide yourself, switch
off "Install updates automatically" in the menu or in the setup. "Check for updates…" always works.

The search asks GitHub for the latest release of this repository and sends nothing about you or your PC
beyond what every web request contains, such as your IP address. When automatic updates are off,
FrameLite never goes online by itself. A download is only installed if its SHA-256 matches the one
GitHub lists for the release.

## Measurements

Windows 11, Ryzen 7 7800X3D, RTX 5060 Ti, 3× 1080p, the same 4K 24 FPS video on all monitors
(`tools/measure.ps1`, December 25, 2026):

| | FrameLite | frame-rust 3.3 |
| --- | ---: | ---: |
| CPU, visible | 0.04 % | 0.60 % |
| RAM (Task Manager), visible | 10 MB | 86–548 MB |
| Committed memory | 98 MB | 635–1,313 MB |
| Graphics memory | 114 MB | 1,380 MB |
| Threads | 13–18 | 117–125 |
| CPU, desktop covered | 0.001 % | 0.012 % |
| RAM, desktop covered | 2 MB | 19 MB |

frame-rust does far more: scenes, web wallpapers, sound, a library with a user interface. Its higher
memory figures include that interface. The CPU figures cover the process itself, not the share of the
Windows compositor (DWM).

On the GPU, FrameLite keeps the video decoder about 1.6 % busy. While the wallpaper is visible, the
whole graphics card draws about 4 W more, including the work of the compositor.

## Why it needs so little

- Videos are converted once, to monitor size and at most 30 FPS.
- The GPU decodes. All monitors share one picture.
- The process wakes about five times per second and hands Windows five frames with timestamps. Two
  more are always in reserve, so the video stays smooth when the PC is busy.
- When nobody can see the desktop, or you pause, everything stops; after 5 seconds the GPU is
  released too. The last picture stays on screen, and playback continues from exactly there.

## Limits

- Videos only. Scene, web and application wallpapers are not supported.
- No sound. All monitors show the same wallpaper.
- Requires Windows 11 and a graphics card with an H.264 decoder.

## Building

Only needs [rustup](https://rustup.rs), no Visual Studio:

```powershell
cargo build --release
```

The setup is the same program: renamed to `frame-lite-setup.exe`, it starts the wizard.

## License

GPL-3.0-only. Embedding behind the desktop icons follows
[frame-rust](https://github.com/aliumutidiz/frame-rust) (GPL-3.0-only).
