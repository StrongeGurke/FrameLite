# FrameLite: design

**Goal:** replace Wallpaper Engine / frame-rust for video wallpapers. 0 % CPU in Task Manager, minimal RAM.

**Starting point (measured December 25, 2026):** frame-rust 3.3 playing 4K H.264 on 3x 1080p:
0.60 % CPU, 86-548 MB RAM, 1.4 GB VRAM, about 120 threads.

## Approaches

| Approach | Verdict |
| --- | --- |
| Fork and remove features | 134,000 lines, and libmpv (99 MB) remains the core. Rejected. |
| Windows MediaEngine | Little code, but its own threads, audio and clock logic. Rejected. |
| **Own player on Media Foundation + D3D11 + DirectComposition** | Full control over threads, buffers and wake-ups. **Chosen.** |

## Rules

1. Every video is prepared once (`optimize.rs`, separate process): monitor size, at most 30 or 60 FPS,
   H.264 without B-frames, in a format that needs no demuxer (`frames.rs`). The player knows only this
   format.
2. One decoder and one stream of pictures per wallpaper, not per monitor (`Channel` in `engine.rs`).
   DirectComposition shows it several times.
3. Frames are prepared in batches and handed over with timestamps (`IPresentationManager`).
   One `Present` per frame was the largest single cost, at 3.3 of 13 ms/s.
4. Every picture has its own texture. Holding on to the decoder's textures blocks it once its supply
   runs out.
5. A wallpaper nobody can see (covered, locked, display off) or that is paused stops at once and
   releases the GPU after 5 s.
   What DirectComposition shows (`Stage`) outlives the player, so the last picture stays on screen
   instead of the Windows wallpaper flashing up, and playback continues with the next frame.
6. The window and conversion run in processes of their own, so their memory does not linger. The player
   is all that keeps running.
7. Program and setup are one file. If its name contains "setup", it runs the wizard (`setup.rs`) and
   copies itself to `%LOCALAPPDATA%\Programs\frame-lite`. `build.rs` writes icon, version info and
   manifest without needing a resource compiler.
8. Window and player share nothing but the files in `%APPDATA%\frame-lite` and a few window messages. The
   player reports every change of state or selection (`app::notify`), so the window never polls.

## Measuring and testing

- Measure CPU only with the cycle counter. Process time advances in 15.6 ms steps and gives random
  values at this scale.
- Good measurements do not prove there is a picture: without `SetSourceRect` everything ran without
  errors and showed black.

## Smooth playback

Version 0.2.0 stuttered now and then. The recorded display times showed why: decoding five frames takes
under 4 ms, but the thread sometimes got its turn up to 70 ms late, while only one frame (42 ms) was
waiting. Two changes fix that:

- Two frames stay in reserve (83 ms).
- The thread runs at `THREAD_PRIORITY_HIGHEST`. It works about 7 ms per second, so it takes nothing
  away from others.

With all processor cores busy, 0.2.0 skipped 55 of 570 frames; now it is 0 of 700.

## Tried and rejected for the GPU

- **NV12 pictures instead of RGB.** Saves about 40 MB of graphics memory and the color conversion, but
  the Windows compositor then converts for every monitor and refresh, and works about twice as much
  (GPU time x clock). Power draw was the same (22.4 W for the whole card, 18.8 W without wallpaper).
- **HEVC or AV1.** Their decoders are Store extensions that not every PC has.
- **Skipping repeated frames.** Real wallpapers have none.

GPU times are only comparable at the same clock speed, so alternate between the versions and multiply
by the clock.

## The window

| Approach | Verdict |
| --- | --- |
| WebView2, Tauri | A browser engine with several processes. Rejected. |
| egui, iced, Slint | Several times the size of the whole program, and hundreds of dependencies. Rejected. |
| WinUI 3 | Needs a runtime that has to be installed. Rejected. |
| **Direct2D, DirectWrite and a swap chain** (`src/app/`) | Everything is part of Windows and adds about 300 KB. **Chosen.** |

- `shell.rs` is a small immediate-mode toolkit: every frame describes the whole window, and widgets are
  known by a hash of their name. State that has to outlive a frame (springs, scroll positions) lies in
  `Memory`.
- Everything that moves is a damped spring (`motion.rs`). A spring keeps its speed when its target
  changes, so interrupted movements stay smooth. Animations run at the refresh rate of the monitor.
- Nothing moves: nothing is drawn. Small endless movements (the bars next to "Now playing") run at 30 Hz
  at most, and only while the window is active.
- Pictures are loaded by worker threads and handed to the GPU a few per frame. A whole page at once took
  up to 37 ms, which was visible while scrolling.
- The theme is black because an OLED display switches black pixels off. The island is black in the light
  theme too.
- There is no support for screen readers yet.

The tray menu is still a classic menu. Windows draws those dark only through unnamed functions of
`uxtheme.dll` (133, 135, 136). If a future Windows drops them, the menu becomes light and nothing else
breaks.

## Workshop

- `steam.rs` uses the Steamworks library that comes with Wallpaper Engine (`steam_api64.dll`), as app
  431960. Subscribing, downloading and deleting are therefore done by Steam itself.
- The Web API would need a key for every user, and downloads outside Steam are not allowed.
- The library is loaded only when the Workshop page is opened or a Workshop wallpaper is deleted. Steam
  shows the app as running until the process ends, so it lives in the process of the window.
- Steam deletes files only after an app closes. Until then `removed` in the settings hides them.

## The desktop

The desktop window has no surface of its own (`WS_EX_NOREDIRECTIONBITMAP`), so ordinary child windows
stay invisible there. The black bars beside a picture that is shown whole are a layered window.

## Updates

- The player only has a timer. Searching, downloading and the dialogs run in a child process
  (`update.rs`), as with all rare work.
- The downloaded setup installs itself (`--install-update`), not the old version. So each version can
  bring its own installation steps, such as replacing a shortcut.
- The new program is written next to the old one and then renamed. If that fails, the old version
  starts again.
- The release says which version it is, and the setup checks that against its own number. Otherwise a
  release with the wrong file would be installed again at every search.
- The checksum comes from GitHub like the file itself. It protects against damaged downloads, not
  against someone who controls the GitHub account. That would take a signature with a separate key.
- The tag must be `v1.2.3` and the file `frame-lite-setup.exe`. Drafts and pre-releases are ignored.

**Not included yet:** scene, web and application wallpapers.

## Downloads from the web (0.6)

| Source | How | Why |
| --- | --- | --- |
| MotionBGs | Reads its pages (`online.rs`) | Made for wallpapers, H.264 in HD and 4K. No interface for programs, so a redesign of the site breaks it. |
| NASA | Its public search interface | Stable, no key. |
| YouTube | yt-dlp and Deno as separate programs (`ytdlp.rs`) | Writing this ourselves is hopeless. Downloaded on request, so the program stays under 1 MB. |

Rejected: Pexels and Pixabay (need a key of each user), Internet Archive (very mixed quality).
Downloads are plain files in `Videos\FrameLite`; the library scans the folder, so there is no list to
keep in step. ffmpeg is used if present, but not fetched: only sound needs it.
