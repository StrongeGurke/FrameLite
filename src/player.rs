//! One decoder, one stream of pictures, any number of monitors.
//!
//! The player wakes only a few times per second, draws several frames in one go and hands them
//! to Windows along with their display time (`IPresentationManager`, Windows 11 and later).

use std::mem::ManuallyDrop;
use std::path::Path;
use std::time::{Duration, Instant};

use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{HANDLE, HWND, RECT};
use windows::Win32::Graphics::CompositionSwapchain::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::WindowsProgramming::QueryInterruptTimePrecise;
use windows::core::{Error, Interface, Owned, Result};

use crate::desktop::{Monitor, Rect};
use crate::frames::{Format, Frames};
use crate::settings::Fit;
use crate::video::Gpu;

/// How many frames are prepared in one go. Fewer wake-ups mean less CPU, but every picture takes
/// up graphics memory.
const BATCH: u32 = 5;
/// This many frames are still waiting when the next ones are prepared. They bridge the moments when
/// the PC is busy.
const RESERVE: u32 = 2;
/// One more is on screen and one is just being swapped.
const PICTURES: u32 = BATCH + RESERVE + 2;

/// Every picture has its own texture. The decoder's do not work for this: it has a fixed supply
/// and stalls when too many of them are held.
struct Picture {
    view: ID3D11VideoProcessorOutputView,
    buffer: IPresentationBuffer,
}

pub struct Player {
    // Order = release order: first everything that depends on the device.
    pictures: Vec<Picture>,
    decoder: IMFTransform,
    /// Reused for every frame; the decoder copies the contents to the GPU right away.
    input: IMFSample,
    input_buffer: IMFMediaBuffer,
    /// One view per decoder texture; the textures come around again and again.
    views: Vec<(usize, u32, ID3D11VideoProcessorInputView)>,
    processor: ID3D11VideoProcessor,
    enumerator: ID3D11VideoProcessorEnumerator,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    surface: IPresentationSurface,
    presenter: IPresentationManager,
    surface_handle: Owned<HANDLE>,
    _gpu: Gpu,
    frames: Frames,
    /// The next frame for the decoder.
    feed: u32,
    /// Frames queued since `zero`.
    queued: u32,
    /// Start of the timeline, in Windows interrupt time (100 ns).
    zero: u64,
}

/// The clock Windows displays the pictures by.
fn clock() -> u64 {
    // SAFETY: query only.
    unsafe { QueryInterruptTimePrecise() }
}

impl Player {
    /// `start` is the frame number to continue from.
    pub fn new(path: &Path, start: u32) -> Result<Self> {
        let frames = Frames::open(path)?;
        let start = start.min(frames.count() - 1);
        let (width, height) = (frames.format.width, frames.format.height);
        let gpu = Gpu::new()?;
        let decoder = create_decoder(&gpu, frames.format)?;
        // SAFETY: ordinary COM calls on live objects; all descriptions are complete.
        unsafe {
            let factory: IPresentationFactory = CreatePresentationFactory(&gpu.device)?;
            if factory.IsPresentationSupported() == 0 {
                return Err(DXGI_ERROR_UNSUPPORTED.into());
            }
            let presenter = factory.CreatePresentationManager()?;
            // 3 = COMPOSITIONOBJECT_ALL_ACCESS
            let surface_handle = Owned::new(DCompositionCreateSurfaceHandle(3, None)?);
            let surface = presenter.CreatePresentationSurface(*surface_handle)?;
            surface.SetAlphaMode(DXGI_ALPHA_MODE_IGNORE)?;
            // Required: without a source rectangle Windows reports no error but shows only black.
            let source = RECT {
                right: width as i32,
                bottom: height as i32,
                ..Default::default()
            };
            surface.SetSourceRect(&source)?;

            let video_device: ID3D11VideoDevice = gpu.device.cast()?;
            let video_context: ID3D11VideoContext = gpu.context.cast()?;
            let rate = DXGI_RATIONAL {
                Numerator: 30,
                Denominator: 1,
            };
            let enumerator = video_device.CreateVideoProcessorEnumerator(
                &D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputFrameRate: rate,
                    InputWidth: width,
                    InputHeight: height,
                    OutputFrameRate: rate,
                    OutputWidth: width,
                    OutputHeight: height,
                    Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                },
            )?;
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;
            // Decoder textures are rounded up to 16 lines (1088 instead of 1080).
            let source = RECT {
                right: width as i32,
                bottom: height as i32,
                ..Default::default()
            };
            video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&source));
            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            if let Ok(context1) = video_context.cast::<ID3D11VideoContext1>() {
                let hd = height > 576;
                context1.VideoProcessorSetStreamColorSpace1(
                    &processor,
                    0,
                    if hd {
                        DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709
                    } else {
                        DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601
                    },
                );
                context1.VideoProcessorSetOutputColorSpace1(
                    &processor,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );
            }
            let mut pictures = Vec::with_capacity(PICTURES as usize);
            for _ in 0..PICTURES {
                let (mut texture, mut view) = (None, None);
                let bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
                let share = D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE;
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BindFlags: bind.0 as u32,
                    MiscFlags: share.0 as u32,
                    ..Default::default()
                };
                gpu.device
                    .CreateTexture2D(&desc, None, Some(&mut texture))?;
                let texture = texture.ok_or_else(Error::empty)?;
                let whole = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                video_device.CreateVideoProcessorOutputView(
                    &texture,
                    &enumerator,
                    &whole,
                    Some(&mut view),
                )?;
                pictures.push(Picture {
                    view: view.ok_or_else(Error::empty)?,
                    buffer: presenter.AddBufferFromResource(&texture)?,
                });
            }

            let input = MFCreateSample()?;
            let input_buffer = MFCreateMemoryBuffer(frames.largest())?;
            input.AddBuffer(&input_buffer)?;
            let mut player = Self {
                pictures,
                decoder,
                input,
                input_buffer,
                views: Vec::new(),
                processor,
                enumerator,
                video_device,
                video_context,
                surface,
                presenter,
                surface_handle,
                _gpu: gpu,
                feed: frames.key_before(start),
                frames,
                queued: 0,
                zero: clock(),
            };
            // Decoding can only begin at a key frame. What was already shown is not shown again.
            while player.feed < start {
                player.decode()?;
            }
            Ok(player)
        }
    }

    /// When frame `n` since `zero` belongs on screen.
    fn time_of(&self, n: u32) -> u64 {
        self.zero + u64::from(n) * 10_000_000_000 / u64::from(self.frames.format.millifps)
    }

    /// How long until `advance` is needed again: while there is still a reserve. Zero means now.
    pub fn wait(&self) -> Duration {
        if self.queued == 0 {
            return Duration::ZERO;
        }
        let at = self.time_of(self.queued.saturating_sub(RESERVE));
        Duration::from_nanos(at.saturating_sub(clock()) * 100)
    }

    pub fn position(&self) -> u32 {
        self.feed
    }

    /// The time in the video that is on screen right now, in seconds.
    pub fn time(&self) -> f64 {
        let waiting = self.time_of(self.queued).saturating_sub(clock()) as f64 / 1e7;
        (f64::from(self.feed) * 1000.0 / f64::from(self.frames.format.millifps) - waiting).max(0.0)
    }

    /// After a pause, playback continues with the next frame without catching up.
    pub fn resume(&mut self) {
        // After a very short one, frames are still waiting and simply go on.
        if self.time_of(self.queued) < clock() {
            self.restart_clock();
        }
    }

    fn restart_clock(&mut self) {
        self.zero = clock();
        self.queued = 0;
    }

    /// Prepares the next frames and queues them for display.
    pub fn advance(&mut self) -> Result<()> {
        // Running late, for example after standby: do not catch up.
        if self.time_of(self.queued) + 2_000_000 < clock() {
            self.restart_clock();
        }
        let mut done = 0;
        for i in 0..self.pictures.len() {
            // SAFETY: query only. A picture is busy while it waits or is on screen.
            if done == BATCH || unsafe { self.pictures[i].buffer.IsAvailable()? } == 0 {
                continue;
            }
            let sample = self.decode()?;
            self.draw(&sample, i)?;
            if self.queued == 0 {
                // Only now: the very first frame takes the decoder longer than it is on screen.
                self.zero = clock();
            }
            // SAFETY: ordinary COM calls; the picture is free and its drawing has been submitted.
            unsafe {
                self.surface.SetBuffer(&self.pictures[i].buffer)?;
                self.presenter.SetTargetTime(SystemInterruptTime {
                    value: self.time_of(self.queued),
                })?;
                self.presenter.Present()?;
            }
            self.queued += 1;
            done += 1;
        }
        if done == 0 {
            // Windows is not displaying anything right now. Skip a frame instead of returning at once.
            self.queued += 1;
        }
        Ok(())
    }

    fn decode(&mut self) -> Result<IMFSample> {
        // A decoder may hold back a few frames. If nothing comes for longer, the file is broken.
        for _ in 0..32 {
            self.feed_one()?;
            if let Some(sample) = self.take_output()? {
                return Ok(sample);
            }
        }
        Err(MF_E_INVALID_STREAM_DATA.into())
    }

    fn feed_one(&mut self) -> Result<()> {
        let size = self.frames.size(self.feed);
        // SAFETY: the buffer fits the largest frame and is ours between `Lock` and `Unlock`.
        unsafe {
            let mut data = std::ptr::null_mut();
            self.input_buffer.Lock(&mut data, None, None)?;
            let read = self
                .frames
                .read(self.feed, std::slice::from_raw_parts_mut(data, size));
            self.input_buffer.Unlock()?;
            read?;
            self.input_buffer.SetCurrentLength(size as u32)?;
            self.decoder.ProcessInput(0, &self.input, 0)?;
        }
        self.feed = (self.feed + 1) % self.frames.count();
        Ok(())
    }

    fn take_output(&self) -> Result<Option<IMFSample>> {
        loop {
            let mut out = [MFT_OUTPUT_DATA_BUFFER::default()];
            let mut status = 0;
            // SAFETY: the decoder provides the picture itself; both fields then pass to us.
            let (result, sample) = unsafe {
                let result = self.decoder.ProcessOutput(0, &mut out, &mut status);
                drop(ManuallyDrop::take(&mut out[0].pEvents));
                (result, ManuallyDrop::take(&mut out[0].pSample))
            };
            match result {
                Ok(()) => return Ok(sample),
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                // The decoder only knows the exact format after the first frame.
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => set_output(&self.decoder)?,
                Err(e) => return Err(e),
            }
        }
    }

    fn view(&mut self, sample: &IMFSample) -> Result<ID3D11VideoProcessorInputView> {
        // SAFETY: ordinary COM calls on live objects.
        unsafe {
            let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            let mut texture: Option<ID3D11Texture2D> = None;
            buffer.GetResource(&ID3D11Texture2D::IID, (&raw mut texture).cast())?;
            let texture = texture.ok_or_else(Error::empty)?;
            let slice = buffer.GetSubresourceIndex()?;
            // The view keeps its texture alive, so the address stays unique.
            let address = texture.as_raw() as usize;
            if let Some((.., view)) = self.views.iter().find(|v| (v.0, v.1) == (address, slice)) {
                return Ok(view.clone());
            }
            let mut desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            desc.Anonymous.Texture2D.ArraySlice = slice;
            let mut view = None;
            self.video_device.CreateVideoProcessorInputView(
                &texture,
                &self.enumerator,
                &desc,
                Some(&mut view),
            )?;
            let view = view.ok_or_else(Error::empty)?;
            // No decoder holds more textures; the limit only guards against endless growth.
            if self.views.len() >= 32 {
                self.views.clear();
            }
            self.views.push((address, slice, view.clone()));
            Ok(view)
        }
    }

    fn draw(&mut self, sample: &IMFSample, picture: usize) -> Result<()> {
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(self.view(sample)?)),
            ..Default::default()
        };
        // SAFETY: ordinary COM calls; `stream` releases the view exactly once.
        unsafe {
            let drawn = self.video_context.VideoProcessorBlt(
                &self.processor,
                &self.pictures[picture].view,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            drawn
        }
    }
}

/// The H.264 decoder of Windows, without the source, demuxer and queues around it.
fn create_decoder(gpu: &Gpu, format: Format) -> Result<IMFTransform> {
    // SAFETY: ordinary COM calls on live objects.
    unsafe {
        let decoder: IMFTransform =
            CoCreateInstance(&CMSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
        let attrs = decoder.GetAttributes()?;
        // Output every frame immediately: our files have no B-frames.
        attrs.SetUINT32(&MF_LOW_LATENCY, 1)?;
        let _ = attrs.SetUINT32(&CODECAPI_AVDecNumWorkerThreads, 1);
        decoder.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.manager.as_raw() as usize)?;

        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        kind.SetUINT64(
            &MF_MT_FRAME_SIZE,
            u64::from(format.width) << 32 | u64::from(format.height),
        )?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        decoder.SetInputType(0, &kind, 0)?;
        set_output(&decoder)?;
        decoder.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        decoder.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(decoder)
    }
}

fn set_output(decoder: &IMFTransform) -> Result<()> {
    // SAFETY: ordinary COM calls; the enumeration ends with MF_E_NO_MORE_TYPES.
    unsafe {
        for i in 0.. {
            let kind = decoder.GetOutputAvailableType(0, i)?;
            if kind.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                return decoder.SetOutputType(0, &kind, 0);
            }
        }
    }
    Ok(())
}

/// What Windows shows in the wallpaper window. It outlives the players: when the GPU is released, the
/// last picture stays on screen instead of the normal Windows wallpaper flashing up.
pub struct Stage {
    // Order = release order.
    screens: Vec<Screen>,
    _target: IDCompositionTarget,
    device: IDCompositionDevice,
    fit: Fit,
    /// When the pictures that are covered by newer ones can go.
    settle_at: Option<Instant>,
}

/// One monitor with its own position and crop.
struct Screen {
    area: Rect,
    frame: IDCompositionVisual,
    /// The current picture and its size.
    image: Option<(IDCompositionVisual, (u32, u32))>,
    /// The one before, until the current one has certainly covered it.
    old: Option<IDCompositionVisual>,
}

const FADE: Duration = Duration::from_millis(700);

impl Stage {
    pub fn new(hwnd: HWND, monitors: &[Monitor], fit: Fit) -> Result<Self> {
        let left = monitors.iter().map(|m| m.bounds.x).min().unwrap_or(0);
        let top = monitors.iter().map(|m| m.bounds.y).min().unwrap_or(0);
        // SAFETY: ordinary COM calls; the window belongs to this process.
        unsafe {
            let device: IDCompositionDevice = DCompositionCreateDevice(None::<&IDXGIDevice>)?;
            let target = device.CreateTargetForHwnd(hwnd, true)?;
            let root = device.CreateVisual()?;
            let mut screens = Vec::new();
            for area in monitors.iter().map(|m| m.bounds) {
                let frame = device.CreateVisual()?;
                frame.SetOffsetX2((area.x - left) as f32)?;
                frame.SetOffsetY2((area.y - top) as f32)?;
                frame.SetClip2(&D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: area.w as f32,
                    bottom: area.h as f32,
                })?;
                root.AddVisual(&frame, false, None)?;
                screens.push(Screen {
                    area,
                    frame,
                    image: None,
                    old: None,
                });
            }
            target.SetRoot(&root)?;
            Ok(Self {
                screens,
                _target: target,
                device,
                fit,
                settle_at: None,
            })
        }
    }

    /// Shows the pictures of `player` on these monitors, all at once. `fade`: over the old ones.
    pub fn show(&mut self, player: &Player, monitors: &[usize], fade: bool) -> Result<()> {
        let Format { width, height, .. } = player.frames.format;
        // SAFETY: ordinary COM calls on live objects.
        unsafe {
            let content = self
                .device
                .CreateSurfaceFromHandle(*player.surface_handle)?;
            let effect = fade.then(|| self.fade_in()).transpose()?;
            for &i in monitors {
                let screen = &mut self.screens[i];
                let image = self.device.CreateVisual()?;
                image.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
                image.SetContent(&content)?;
                place(&image, (width, height), screen.area, self.fit)?;
                if let Some(old) = screen.old.take() {
                    screen.frame.RemoveVisual(&old)?;
                }
                let old = screen.image.take().map(|(old, _)| old);
                screen.frame.AddVisual(&image, true, old.as_ref())?;
                if let Some(old) = old {
                    if let Some(effect) = &effect {
                        image.SetEffect(effect)?;
                    }
                    // Even without a fade the old picture has to stay for now: the new one is empty
                    // until Windows displays its first frame, and the desktop would flash through.
                    screen.old = Some(old);
                    self.settle_at = Some(Instant::now() + FADE + Duration::from_millis(50));
                }
                screen.image = Some((image, (width, height)));
            }
            self.device.Commit()
        }
    }

    unsafe fn fade_in(&self) -> Result<IDCompositionEffectGroup> {
        // SAFETY: ordinary COM calls on live objects.
        unsafe {
            let curve = self.device.CreateAnimation()?;
            let t = FADE.as_secs_f32();
            // 3t² - 2t³: starts and ends gently.
            curve.AddCubic(0.0, 0.0, 0.0, 3.0 / (t * t), -2.0 / (t * t * t))?;
            curve.End(f64::from(t), 1.0)?;
            let effect = self.device.CreateEffectGroup()?;
            effect.SetOpacity(&curve)?;
            Ok(effect)
        }
    }

    /// Removes the pictures that newer ones cover, so Windows has less to compose. Says when to come back.
    pub fn settle(&mut self) -> Option<Instant> {
        let at = self.settle_at?;
        if Instant::now() < at {
            return Some(at);
        }
        self.settle_at = None;
        // SAFETY: ordinary COM calls; if one fails, the picture is merely composed less efficiently.
        unsafe {
            for screen in &mut self.screens {
                if let Some(old) = screen.old.take() {
                    let _ = screen.frame.RemoveVisual(&old);
                    if let Some((image, _)) = &screen.image {
                        let _ = image.SetEffect(None::<&IDCompositionEffect>);
                    }
                }
            }
            let _ = self.device.Commit();
        }
        None
    }

    pub fn set_fit(&mut self, fit: Fit) -> Result<()> {
        self.fit = fit;
        for screen in &self.screens {
            if let Some((image, size)) = &screen.image {
                place(image, *size, screen.area, fit)?;
            }
        }
        // SAFETY: ordinary COM call.
        unsafe { self.device.Commit() }
    }

    /// Takes the picture off these monitors.
    pub fn clear(&mut self, monitors: &[usize]) {
        // SAFETY: ordinary COM calls on live objects.
        unsafe {
            for &i in monitors {
                let screen = &mut self.screens[i];
                screen.image = None;
                screen.old = None;
                let _ = screen.frame.RemoveAllVisuals();
            }
            let _ = self.device.Commit();
        }
    }
}

fn place(image: &IDCompositionVisual, size: (u32, u32), area: Rect, fit: Fit) -> Result<()> {
    let (w, h) = (f64::from(size.0), f64::from(size.1));
    let (x, y) = (f64::from(area.w) / w, f64::from(area.h) / h);
    let (x, y) = match fit {
        Fit::Fill => (x.max(y), x.max(y)),
        Fit::Whole => (x.min(y), x.min(y)),
        Fit::Stretch => (x, y),
    };
    // SAFETY: ordinary COM call.
    unsafe {
        image.SetTransform2(&Matrix3x2 {
            M11: x as f32,
            M22: y as f32,
            M31: ((f64::from(area.w) - w * x) / 2.0) as f32,
            M32: ((f64::from(area.h) - h * y) / 2.0) as f32,
            ..Default::default()
        })
    }
}
