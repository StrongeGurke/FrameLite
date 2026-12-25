# frame-lite: design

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
5. All monitors covered, locked or off: pause at once, release the GPU after 5 s.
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

**Not included yet:** scene, web and application wallpapers, sound, different wallpapers per monitor, playlists.
