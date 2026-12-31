# FrameLite

Video wallpapers for Windows 11, with a library, the Steam Workshop, downloads from the web and next to
no CPU and memory.
A replacement for Wallpaper Engine if you use video wallpapers. One file, under 1 MB.

## Install

1. **[Download frame-lite-setup.exe](https://github.com/StrongeGurke/FrameLite/releases/latest/download/frame-lite-setup.exe)** and open it.
2. Click **Install**, then **Open FrameLite**.
3. Pick a wallpaper. A few seconds later it is playing.

No administrator rights needed. The program is not code-signed, so Windows may show "Windows protected
your PC". In that case click **More info**, then **Run anyway**.

**Update:** happens by itself, see [Updates](#updates). Version 0.3.1 and older cannot do that yet:
download and open the new setup once; your settings are kept.
**Uninstall:** in FrameLite under Settings, or in Windows Settings → Apps → Installed apps. Your own
videos and your Workshop library stay, everything else is removed.

## Verifying downloads

The program is not code-signed yet ([code signing policy](docs/CODE_SIGNING.md)). Releases built by the
[release workflow](.github/workflows/release.yml) come with `SHA256SUMS.txt`, an SBOM and a provenance
attestation, which you can check with the [GitHub CLI](https://cli.github.com):

```
gh attestation verify frame-lite-setup.exe --repo StrongeGurke/FrameLite
```

Releases up to 0.6.0 were uploaded by hand and have no attestation. An attestation is not a Windows
publisher signature and does not affect the SmartScreen warning.

## Use

Open FrameLite from the Start menu or by clicking the orange icon next to the clock (Windows may hide it
behind the small ^ arrow). A right click on the icon has the most important commands.

- **Library:** your Workshop videos and your own files. Add videos with the button or drop them on the
  window. Search, sort, mark favorites, delete.
- **Workshop:** browse, search and filter the videos in the Workshop of Wallpaper Engine, subscribe,
  and set them as wallpaper.
- **Discover:** download live wallpapers from [MotionBGs](https://motionbgs.com), videos from the
  [NASA library](https://images.nasa.gov) and from YouTube. Click a picture to download it.
- **Displays:** click a wallpaper to choose on which displays it plays.
- **The island at the top** shows what is playing. Click the round picture to pause, skip or change the
  volume.
- **Settings:** AMOLED or light theme, slideshow, size, 30 or 60 FPS, volume, when to pause, start with
  Windows, updates.

### What the Workshop needs

The Workshop belongs to Wallpaper Engine. To browse it, Steam has to be running, and Wallpaper Engine has
to be in your account and installed. It does not have to run. While FrameLite is connected, Steam shows
your friends that you are using Wallpaper Engine. The connection ends when you close the window.
Subscribing and deleting in FrameLite does the same as in Steam. Your own videos work without any of it.

### Downloads

Downloads are saved in `Videos\FrameLite` and appear in the library by themselves. Removing one there
moves it to the recycle bin; uninstalling FrameLite keeps them all. Closing the window cancels a running
download from MotionBGs or NASA.

YouTube works through [yt-dlp](https://github.com/yt-dlp/yt-dlp), which needs
[Deno](https://deno.com). Neither is part of FrameLite: **Set up** downloads both from their releases on
GitHub (about 60 MB), checks their SHA-256 sums and keeps them in `%LOCALAPPDATA%\frame-lite\tools`.
yt-dlp is renewed when it is older than a week.

- Search shows short videos. You can also paste a link, including one from another site that yt-dlp
  supports. Videos over an hour are refused.
- Without [ffmpeg](https://ffmpeg.org) on your PATH, YouTube videos are saved without sound.
- YouTube refuses downloads from some internet addresses, often those of VPNs, until you sign in.
  FrameLite does not sign in for you.

The videos belong to their creators; check the terms of a site before you use more than your own
desktop. NASA's are mostly free to use, see its
[media guidelines](https://www.nasa.gov/nasa-brand-center/images-and-media/).

### Command line

`%LOCALAPPDATA%\Programs\frame-lite\frame-lite.exe` also understands:

| Command | Effect |
| --- | --- |
| `frame-lite.exe "<video or Workshop folder>"` | Set the wallpaper on all displays |
| `frame-lite.exe --open` | Open the window |
| `frame-lite.exe --status` | State and last error |
| `frame-lite.exe --check-for-updates` | Look for a new version |
| `frame-lite.exe --quit` | Quit |
| `frame-lite.exe --uninstall --quiet` | Uninstall without asking |

The first time you use a video, it is prepared for a few seconds. The original is left untouched. The
prepared version is stored in `%LOCALAPPDATA%\frame-lite\cache` (up to 2 GB, the oldest go first) and
can be deleted at any time.

## Updates

FrameLite looks for a new version one minute after it starts and then every six hours, and installs it
by itself while its window is closed. The wallpaper restarts for a moment; settings and pause are kept.
To decide yourself, switch off "Install updates automatically". "Check now" always works.

The search asks GitHub for the latest release of this repository and sends nothing about you or your PC
beyond what every web request contains, such as your IP address. A download is only installed if its
SHA-256 matches the one GitHub lists for the release.

When automatic updates are off, FrameLite goes online only while you use the Workshop or Discover page.
Discover asks the chosen site for your search words and pictures.

## Measurements

Windows 11, Ryzen 7 7800X3D, RTX 5060 Ti, 3× 1080p, a 24 FPS video on all displays, December 2026:

| | FrameLite 0.5 | frame-rust 3.3 |
| --- | ---: | ---: |
| CPU, visible | 0.04 % | 0.60 % |
| RAM (Task Manager), visible | 10 MB | 86–548 MB |
| Committed memory | 99 MB | 635–1,313 MB |
| Graphics memory | 114 MB | 1,380 MB |
| Threads | 18 | 117–125 |
| CPU, paused or covered | under 0.001 % | 0.012 % |
| RAM, paused or covered | 1–2 MB | 19 MB |

60 FPS takes about twice the CPU (0.10 %), sound about 10 MB more memory. Different wallpapers on
different displays need a decoder each.

The window is a process of its own that exists only while it is open. It takes 17 MB with the library,
about 40 MB with the Workshop, and up to 200 MB while a preview plays. When nothing moves, it uses no CPU.

frame-rust does more: scenes and web wallpapers. Its higher memory figures include its interface. The CPU
figures cover the process itself, not the share of the Windows compositor (DWM).

## Why it needs so little

- Videos are converted once, to monitor size and at most 30 (or 60) FPS.
- The GPU decodes. Displays with the same wallpaper share one picture.
- The process wakes about five times per second and hands Windows five frames with timestamps. Two
  more are always in reserve, so the video stays smooth when the PC is busy.
- When nobody can see the desktop, or you pause, everything stops; after 5 seconds the GPU is
  released too. The last picture stays on screen, and playback continues from exactly there.
- The window draws only when something moves.

## Limits

- Videos only. Scene, web and application wallpapers are not supported; the Workshop page shows only
  videos.
- The window does not work with screen readers yet. The keyboard does work.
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
