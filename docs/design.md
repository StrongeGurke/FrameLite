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

1. Every video is prepared once (`optimize.rs`, separate process): monitor size, at most 30 FPS, H.264
   without B-frames, in a format that needs no demuxer (`frames.rs`). The player knows only this format.
2. One decoder and one stream of pictures for all monitors. DirectComposition shows it several times.
3. Frames are prepared in batches and handed over with timestamps (`IPresentationManager`).
   One `Present` per frame was the largest single cost, at 3.3 of 13 ms/s.
4. Every picture has its own texture. Holding on to the decoder's textures blocks it once its supply
   runs out.
5. All monitors covered, locked, off, or paused by the user: stop at once, release the GPU after 5 s.
   What DirectComposition shows (`Stage`) outlives the player, so the last picture stays on screen
   instead of the Windows wallpaper flashing up, and playback continues with the next frame.
6. Dialogs and conversion run in short-lived child processes, so their memory does not linger.
7. Program and setup are one file. If its name contains "setup", it runs the wizard (`setup.rs`) and
   copies itself to `%LOCALAPPDATA%\Programs\frame-lite`. The wallpaper is prepared before anything is
   installed, so an unplayable video changes nothing. `build.rs` writes icon, version info and manifest
   without needing a resource compiler.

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

## Dark mode

Dark by default; light mode is a check box in the setup and in the menu (`ui.rs`). Windows draws menus
and classic controls dark only through unnamed functions of `uxtheme.dll` (133, 135, 136). If a future
Windows drops them, menus become light again and nothing else breaks. Check boxes, list lines and message
dialogs are drawn by FrameLite, because Windows has no dark version of them. High contrast always
wins.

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

**Not included yet:** scene, web and application wallpapers, sound, different wallpapers per monitor, playlists.
