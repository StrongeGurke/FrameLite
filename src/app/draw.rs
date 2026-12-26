//! Drawing with Direct2D into a window that Windows composes with transparency.
//!
//! All coordinates are independent of the display scaling; `Canvas` converts them.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Error, HSTRING, Interface, PCWSTR, Result, w};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn hex(rgb: u32) -> Self {
        Self {
            r: (rgb >> 16 & 0xff) as f32 / 255.0,
            g: (rgb >> 8 & 0xff) as f32 / 255.0,
            b: (rgb & 0xff) as f32 / 255.0,
            a: 1.0,
        }
    }

    /// The same color, more transparent.
    pub const fn alpha(self, a: f32) -> Self {
        Self {
            a: self.a * a,
            ..self
        }
    }

    pub fn mix(self, to: Self, t: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Self {
            r: mix(self.r, to.r),
            g: mix(self.g, to.g),
            b: mix(self.b, to.b),
            a: mix(self.a, to.a),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct R {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl R {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn center(self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    pub fn around((x, y): (f32, f32), w: f32, h: f32) -> Self {
        Self::new(x - w / 2.0, y - h / 2.0, w, h)
    }

    /// Smaller by `d` on every side; larger if negative.
    pub fn inset(self, d: f32) -> Self {
        Self::new(
            self.x + d,
            self.y + d,
            (self.w - 2.0 * d).max(0.0),
            (self.h - 2.0 * d).max(0.0),
        )
    }

    pub fn moved(self, x: f32, y: f32) -> Self {
        Self::new(self.x + x, self.y + y, self.w, self.h)
    }

    pub fn has(self, (x, y): (f32, f32)) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub fn cut(self, by: Self) -> Self {
        let (x, y) = (self.x.max(by.x), self.y.max(by.y));
        let (r, b) = (self.right().min(by.right()), self.bottom().min(by.bottom()));
        Self::new(x, y, (r - x).max(0.0), (b - y).max(0.0))
    }

    pub fn mix(self, to: Self, t: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Self::new(
            mix(self.x, to.x),
            mix(self.y, to.y),
            mix(self.w, to.w),
            mix(self.h, to.h),
        )
    }
}

impl From<R> for D2D_RECT_F {
    fn from(r: R) -> Self {
        Self {
            left: r.x,
            top: r.y,
            right: r.x + r.w,
            bottom: r.y + r.h,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Start,
    Center,
    End,
}

#[derive(Clone, Copy, PartialEq)]
enum Setting {
    Plain,
    Centered,
    Icon,
}

/// Font size and weight.
#[derive(Clone, Copy, PartialEq)]
pub struct Font(pub f32, pub i32);

pub const REGULAR: i32 = 400;
pub const SEMIBOLD: i32 = 600;
pub const BOLD: i32 = 700;

const ICONS: PCWSTR = w!("Segoe Fluent Icons");

struct Text {
    layout: IDWriteTextLayout,
    w: f32,
    h: f32,
    /// The last frame it was used in.
    used: u64,
}

/// Pixels in main memory, blue-green-red-alpha, premultiplied.
#[derive(Clone)]
pub struct Pixels {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

/// Pixels in graphics memory.
pub struct Picture {
    bitmap: ID2D1Bitmap1,
    brush: ID2D1BitmapBrush1,
    pub w: u32,
    pub h: u32,
}

impl Picture {
    /// Replaces the contents; the size must be the same.
    pub fn update(&self, pixels: &Pixels) -> bool {
        if (pixels.w, pixels.h) != (self.w, self.h)
            || pixels.data.len() < self.w as usize * self.h as usize * 4
        {
            return false;
        }
        let data = pixels.data.as_ptr().cast();
        // SAFETY: `data` has `h` rows of `w` pixels, as just checked.
        unsafe { self.bitmap.CopyFromMemory(None, data, self.w * 4) }.is_ok()
    }
}

pub struct Canvas {
    // Order = release order.
    texts: RefCell<HashMap<u64, Text>>,
    brush: ID2D1SolidColorBrush,
    round_caps: ID2D1StrokeStyle,
    ctx: ID2D1DeviceContext,
    swap: IDXGISwapChain1,
    factory: ID2D1Factory1,
    write: IDWriteFactory,
    composition: (
        IDCompositionDevice,
        IDCompositionTarget,
        IDCompositionVisual,
    ),
    _gpu: ID3D11Device,
    pixels: (u32, u32),
    scale: f32,
    alpha: Cell<f32>,
    transform: Cell<Matrix3x2>,
    frame: Cell<u64>,
}

const STILL: Matrix3x2 = Matrix3x2 {
    M11: 1.0,
    M12: 0.0,
    M21: 0.0,
    M22: 1.0,
    M31: 0.0,
    M32: 0.0,
};

const PIXEL_FORMAT: D2D1_PIXEL_FORMAT = D2D1_PIXEL_FORMAT {
    format: DXGI_FORMAT_B8G8R8A8_UNORM,
    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
};

impl Canvas {
    pub fn new(hwnd: HWND, pixels: (u32, u32), scale: f32) -> Result<Self> {
        let pixels = (pixels.0.max(1), pixels.1.max(1));
        // SAFETY: ordinary COM calls; all descriptions are complete.
        unsafe {
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT
                | D3D11_CREATE_DEVICE_SINGLETHREADED
                | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS;
            let create = |kind: D3D_DRIVER_TYPE| {
                let mut gpu = None;
                D3D11CreateDevice(
                    None,
                    kind,
                    HMODULE::default(),
                    flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut gpu),
                    None,
                    None,
                )
                .and_then(|()| gpu.ok_or_else(Error::empty))
            };
            // Without a graphics card, for example over Remote Desktop, the processor draws.
            let gpu: ID3D11Device =
                create(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create(D3D_DRIVER_TYPE_WARP))?;
            let dxgi: IDXGIDevice1 = gpu.cast()?;
            // No queue of finished frames: what is drawn is seen with the next refresh.
            dxgi.SetMaximumFrameLatency(1)?;
            let adapter = dxgi.GetAdapter()?;
            let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;
            let swap = dxgi_factory.CreateSwapChainForComposition(
                &gpu,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: pixels.0,
                    Height: pixels.1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                    ..Default::default()
                },
                None,
            )?;
            let device: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let target = device.CreateTargetForHwnd(hwnd, true)?;
            let visual = device.CreateVisual()?;
            visual.SetContent(&swap)?;
            target.SetRoot(&visual)?;
            device.Commit()?;

            let factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let ctx = factory
                .CreateDevice(&dxgi)?
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = ctx.CreateSolidColorBrush(&color(Color::hex(0)), None)?;
            let caps = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                ..Default::default()
            };
            let factory0: ID2D1Factory = factory.cast()?;
            let round_caps = factory0.CreateStrokeStyle(&caps, None)?;
            let canvas = Self {
                texts: RefCell::default(),
                brush,
                round_caps,
                ctx,
                swap,
                factory,
                write: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
                composition: (device, target, visual),
                _gpu: gpu,
                pixels,
                scale,
                alpha: Cell::new(1.0),
                transform: Cell::new(STILL),
                frame: Cell::new(0),
            };
            canvas.set_target()?;
            Ok(canvas)
        }
    }

    fn set_target(&self) -> Result<()> {
        // SAFETY: ordinary COM calls on live objects.
        unsafe {
            let surface: IDXGISurface = self.swap.GetBuffer(0)?;
            let dpi = 96.0 * self.scale;
            let properties = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: PIXEL_FORMAT,
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let target = self
                .ctx
                .CreateBitmapFromDxgiSurface(&surface, Some(&properties))?;
            self.ctx.SetTarget(&target);
            self.ctx.SetDpi(dpi, dpi);
        }
        Ok(())
    }

    pub fn resize(&mut self, pixels: (u32, u32), scale: f32) -> Result<()> {
        let pixels = (pixels.0.max(1), pixels.1.max(1));
        if (pixels, scale) == (self.pixels, self.scale) {
            return Ok(());
        }
        (self.pixels, self.scale) = (pixels, scale);
        // SAFETY: nothing refers to the old buffers any more once the target is gone.
        unsafe {
            self.ctx.SetTarget(None);
            let (w, h) = pixels;
            self.swap
                .ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
        }
        self.set_target()
    }

    pub fn size(&self) -> (f32, f32) {
        (
            self.pixels.0 as f32 / self.scale,
            self.pixels.1 as f32 / self.scale,
        )
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    pub fn begin(&self, back: Color) {
        self.frame.set(self.frame.get() + 1);
        self.alpha.set(1.0);
        self.transform.set(STILL);
        // SAFETY: ordinary COM calls on live objects.
        unsafe {
            self.ctx.BeginDraw();
            self.ctx.SetTransform(&STILL);
            self.ctx.Clear(Some(&color(back)));
        }
    }

    /// Shows the frame with the next refresh of the monitor and waits for it. An error means that
    /// the graphics device is lost.
    pub fn end(&self) -> Result<()> {
        // SAFETY: ordinary COM calls on live objects.
        unsafe {
            self.ctx.EndDraw(None, None)?;
            self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        let mut texts = self.texts.borrow_mut();
        if texts.len() > 600 {
            let now = self.frame.get();
            texts.retain(|_, t| now - t.used < 60);
        }
        Ok(())
    }

    /// Everything drawn from now on is this much more transparent. Returns the value to restore.
    pub fn fade(&self, alpha: f32) -> f32 {
        let old = self.alpha.get();
        self.alpha.set(old * alpha.clamp(0.0, 1.0));
        old
    }

    pub fn unfade(&self, old: f32) {
        self.alpha.set(old);
    }

    /// Everything drawn from now on is scaled around a point. Returns the value to restore.
    pub fn zoom(&self, (x, y): (f32, f32), by: f32) -> Matrix3x2 {
        let old = self.transform.get();
        let zoom = Matrix3x2 {
            M11: by,
            M22: by,
            M31: x - x * by,
            M32: y - y * by,
            ..STILL
        };
        self.set_transform(zoom * old);
        old
    }

    pub fn set_transform(&self, to: Matrix3x2) {
        self.transform.set(to);
        // SAFETY: ordinary COM call.
        unsafe { self.ctx.SetTransform(&to) };
    }

    pub fn clip(&self, area: R) {
        // SAFETY: ordinary COM call; every call has its `unclip`.
        unsafe {
            self.ctx
                .PushAxisAlignedClip(&area.into(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
    }

    pub fn unclip(&self) {
        // SAFETY: ordinary COM call.
        unsafe { self.ctx.PopAxisAlignedClip() };
    }

    fn paint(&self, with: Color) -> &ID2D1SolidColorBrush {
        // SAFETY: ordinary COM call.
        unsafe { self.brush.SetColor(&color(with.alpha(self.alpha.get()))) };
        &self.brush
    }

    pub fn fill(&self, area: R, with: Color) {
        // SAFETY: ordinary COM call.
        unsafe { self.ctx.FillRectangle(&area.into(), self.paint(with)) };
    }

    pub fn round(&self, area: R, radius: f32, with: Color) {
        // SAFETY: ordinary COM call.
        unsafe {
            self.ctx
                .FillRoundedRectangle(&rounded(area, radius), self.paint(with));
        }
    }

    /// An outline that lies completely inside `area`.
    pub fn outline(&self, area: R, radius: f32, width: f32, with: Color) {
        let shape = rounded(area.inset(width / 2.0), radius - width / 2.0);
        // SAFETY: ordinary COM call.
        unsafe {
            self.ctx
                .DrawRoundedRectangle(&shape, self.paint(with), width, None);
        }
    }

    pub fn dot(&self, center: (f32, f32), radius: f32, with: Color) {
        let area = R::around(center, radius * 2.0, radius * 2.0);
        self.round(area, radius, with);
    }

    /// A soft shadow around `area`, reaching `size` outwards.
    pub fn shadow(&self, area: R, radius: f32, size: f32, strength: f32) {
        const LAYERS: i32 = 16;
        for i in 0..LAYERS {
            let out = size * (1.0 - i as f32 / LAYERS as f32);
            // Denser toward the inside, like a real blur.
            let part = (1.0 - out / size + 0.06) * 2.0 / LAYERS as f32;
            let layer = area.inset(-out).moved(0.0, size * 0.18);
            self.round(layer, radius + out, Color::hex(0).alpha(strength * part));
        }
    }

    /// A vertical transition from `top` to `bottom`.
    pub fn gradient(&self, area: R, radius: f32, top: Color, bottom: Color) {
        let alpha = self.alpha.get();
        let stops = [(0.0, top), (1.0, bottom)].map(|(position, c)| D2D1_GRADIENT_STOP {
            position,
            color: color(c.alpha(alpha)),
        });
        // SAFETY: ordinary COM calls; if one fails, the transition is merely missing.
        unsafe {
            let base: ID2D1RenderTarget = self.ctx.clone().into();
            let brush = base
                .CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
                .and_then(|stops| {
                    let line = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                        startPoint: point((area.x, area.y)),
                        endPoint: point((area.x, area.bottom())),
                    };
                    base.CreateLinearGradientBrush(&line, None, &stops)
                });
            if let Ok(brush) = brush {
                self.ctx
                    .FillRoundedRectangle(&rounded(area, radius), &brush);
            }
        }
    }

    /// Part of a circle, starting at the top. `from` and `length` in turns, 0 to 1.
    pub fn arc(
        &self,
        center: (f32, f32),
        radius: f32,
        from: f32,
        length: f32,
        width: f32,
        with: Color,
    ) {
        let length = length.clamp(0.0, 0.9999);
        if length <= 0.0 {
            return;
        }
        let at = |turn: f32| {
            let angle = (turn - 0.25) * std::f32::consts::TAU;
            point((
                center.0 + radius * angle.cos(),
                center.1 + radius * angle.sin(),
            ))
        };
        // SAFETY: ordinary COM calls; if one fails, the arc is merely missing.
        unsafe {
            let Ok(path) = self.factory.CreatePathGeometry() else {
                return;
            };
            if let Ok(sink) = path.Open() {
                sink.BeginFigure(at(from), D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: at(from + length),
                    size: D2D_SIZE_F {
                        width: radius,
                        height: radius,
                    },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: if length > 0.5 {
                        D2D1_ARC_SIZE_LARGE
                    } else {
                        D2D1_ARC_SIZE_SMALL
                    },
                });
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                let _ = sink.Close();
            }
            self.ctx
                .DrawGeometry(&path, self.paint(with), width, &self.round_caps);
        }
    }

    // ------------------------------------------------------------ Text

    fn layout(
        &self,
        text: &str,
        font: Font,
        w: f32,
        lines: u32,
        look: Setting,
    ) -> Result<(IDWriteTextLayout, f32, f32)> {
        let icons = look == Setting::Icon;
        let mut key = DefaultHasher::new();
        (
            text,
            font.0.to_bits(),
            font.1,
            w.to_bits(),
            lines,
            look as u8,
        )
            .hash(&mut key);
        let key = key.finish();
        let mut texts = self.texts.borrow_mut();
        if let Some(known) = texts.get_mut(&key) {
            known.used = self.frame.get();
            return Ok((known.layout.clone(), known.w, known.h));
        }
        let family = match font.0 {
            _ if icons => ICONS,
            size if size >= 19.0 => w!("Segoe UI Variable Display"),
            _ => w!("Segoe UI Variable Text"),
        };
        let line = (font.0 * 1.4).round();
        let wide: Vec<u16> = HSTRING::from(text).to_vec();
        // SAFETY: ordinary COM calls; `metrics` is writable.
        unsafe {
            let format = self.write.CreateTextFormat(
                family,
                None,
                DWRITE_FONT_WEIGHT(font.1),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font.0,
                w!("en-us"),
            )?;
            if lines < 2 {
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            } else {
                format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line, line * 0.78)?;
            }
            if look == Setting::Centered {
                format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            }
            let height = line * lines.max(1) as f32 + 1.0;
            let layout = self
                .write
                .CreateTextLayout(&wide, &format, w.max(0.0), height)?;
            if !icons {
                let dots = self.write.CreateEllipsisTrimmingSign(&format)?;
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                };
                layout.SetTrimming(&trimming, &dots)?;
            }
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            let new = Text {
                layout: layout.clone(),
                w: metrics.widthIncludingTrailingWhitespace.min(w),
                h: metrics.height.min(height),
                used: self.frame.get(),
            };
            let size = (new.w, new.h);
            texts.insert(key, new);
            Ok((layout, size.0, size.1))
        }
    }

    /// The size of `text` in one line.
    pub fn measure(&self, text: &str, font: Font) -> (f32, f32) {
        self.layout(text, font, 10_000.0, 1, Setting::Plain)
            .map_or((0.0, 0.0), |(_, w, h)| (w, h))
    }

    /// One line, vertically centered in `area`. What does not fit ends in "…".
    pub fn text(&self, text: &str, font: Font, area: R, align: Align, with: Color) {
        self.draw_text(text, font, area, align, with, Setting::Plain);
    }

    /// The height of `text` in at most `lines` lines.
    pub fn paragraph_height(&self, text: &str, font: Font, width: f32, lines: u32) -> f32 {
        self.layout(text, font, width, lines.max(2), Setting::Plain)
            .map_or(0.0, |(_, _, h)| h)
    }

    /// Several lines from the top of `area`. Returns their height.
    pub fn paragraph(&self, text: &str, font: Font, area: R, lines: u32, with: Color) -> f32 {
        self.lines(text, font, area, lines, with, Setting::Plain)
    }

    pub fn paragraph_centered(
        &self,
        text: &str,
        font: Font,
        area: R,
        lines: u32,
        with: Color,
    ) -> f32 {
        self.lines(text, font, area, lines, with, Setting::Centered)
    }

    fn lines(
        &self,
        text: &str,
        font: Font,
        area: R,
        lines: u32,
        with: Color,
        look: Setting,
    ) -> f32 {
        let Ok((layout, _, h)) = self.layout(text, font, area.w, lines.max(2), look) else {
            return 0.0;
        };
        self.draw_layout(&layout, (area.x, area.y), with, true);
        h
    }

    pub fn icon(&self, glyph: char, size: f32, center: (f32, f32), with: Color) {
        let area = R::around(center, size * 2.0, size * 2.0);
        let glyph = glyph.to_string();
        self.draw_text(
            &glyph,
            Font(size, REGULAR),
            area,
            Align::Center,
            with,
            Setting::Icon,
        );
    }

    fn draw_text(&self, text: &str, font: Font, area: R, align: Align, with: Color, look: Setting) {
        // Only the width at which it is cut off matters, so moving things need no new layout.
        let natural = self
            .layout(text, font, 10_000.0, 1, look)
            .map_or(0.0, |l| l.1);
        let width = if natural <= area.w {
            10_000.0
        } else {
            area.w.floor()
        };
        let Ok((layout, w, h)) = self.layout(text, font, width, 1, look) else {
            return;
        };
        let x = match align {
            Align::Start => area.x,
            Align::Center => area.x + (area.w - w) / 2.0,
            Align::End => area.right() - w,
        };
        self.draw_layout(&layout, (x, area.y + (area.h - h) / 2.0), with, false);
    }

    fn draw_layout(&self, layout: &IDWriteTextLayout, at: (f32, f32), with: Color, clip: bool) {
        // Whole pixels keep text sharp.
        let snap = |v: f32| (v * self.scale).round() / self.scale;
        let options = if clip {
            D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT
        } else {
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT
        };
        // SAFETY: ordinary COM call.
        unsafe {
            self.ctx.DrawTextLayout(
                point((snap(at.0), snap(at.1))),
                layout,
                self.paint(with),
                options,
            );
        }
    }

    /// The horizontal position before the character with this UTF-16 index.
    pub fn caret(&self, text: &str, font: Font, index: usize) -> f32 {
        let Ok((layout, ..)) = self.layout(text, font, 10_000.0, 1, Setting::Plain) else {
            return 0.0;
        };
        let (mut x, mut y) = (0.0, 0.0);
        let mut hit = DWRITE_HIT_TEST_METRICS::default();
        // SAFETY: the outputs are writable.
        unsafe {
            let _ = layout.HitTestTextPosition(index as u32, false, &mut x, &mut y, &mut hit);
        }
        x
    }

    /// The UTF-16 index of the character boundary closest to `x`.
    pub fn index_at(&self, text: &str, font: Font, x: f32) -> usize {
        let Ok((layout, ..)) = self.layout(text, font, 10_000.0, 1, Setting::Plain) else {
            return 0;
        };
        let (mut trailing, mut inside) = Default::default();
        let mut hit = DWRITE_HIT_TEST_METRICS::default();
        // SAFETY: the outputs are writable.
        unsafe {
            let _ = layout.HitTestPoint(x, 0.0, &mut trailing, &mut inside, &mut hit);
        }
        let after = if trailing.as_bool() { hit.length } else { 0 };
        (hit.textPosition + after) as usize
    }

    // ------------------------------------------------------------ Pictures

    pub fn upload(&self, pixels: &Pixels) -> Result<Picture> {
        if pixels.data.len() < pixels.w as usize * pixels.h as usize * 4 {
            return Err(Error::empty());
        }
        let size = D2D_SIZE_U {
            width: pixels.w,
            height: pixels.h,
        };
        let properties = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: PIXEL_FORMAT,
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        // SAFETY: the data has `h` rows of `w` pixels, as just checked.
        unsafe {
            let data = Some(pixels.data.as_ptr().cast());
            let bitmap = self
                .ctx
                .CreateBitmap(size, data, pixels.w * 4, &properties)?;
            let how = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
            };
            let brush = self.ctx.CreateBitmapBrush(&bitmap, Some(&how), None)?;
            Ok(Picture {
                bitmap,
                brush,
                w: pixels.w,
                h: pixels.h,
            })
        }
    }

    /// Fills `area` with the picture; whatever sticks out is cropped. `zoom` magnifies it inside.
    pub fn picture(&self, picture: &Picture, area: R, radius: f32, zoom: f32, alpha: f32) {
        let (w, h) = (picture.w as f32, picture.h as f32);
        let scale = (area.w / w).max(area.h / h) * zoom;
        // Small pictures look much better enlarged this way.
        let mode = if scale * self.scale > 1.05 {
            D2D1_INTERPOLATION_MODE_CUBIC
        } else {
            D2D1_INTERPOLATION_MODE_LINEAR
        };
        // SAFETY: ordinary COM calls on live objects.
        unsafe {
            let brush = &picture.brush;
            brush.SetInterpolationMode1(mode);
            brush.SetOpacity(alpha * self.alpha.get());
            brush.SetTransform(&Matrix3x2 {
                M11: scale,
                M22: scale,
                M31: area.x + (area.w - w * scale) / 2.0,
                M32: area.y + (area.h - h * scale) / 2.0,
                ..STILL
            });
            self.ctx.FillRoundedRectangle(&rounded(area, radius), brush);
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: a new canvas for the same window needs the old one to be gone from it.
        unsafe {
            self.ctx.SetTarget(None);
            let (device, target, visual) = &self.composition;
            let _ = visual.SetContent(None::<&windows::core::IUnknown>);
            let _ = target.SetRoot(None::<&IDCompositionVisual>);
            let _ = device.Commit();
        }
    }
}

fn color(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

fn point((x, y): (f32, f32)) -> D2D_POINT_2F {
    D2D_POINT_2F { x, y }
}

fn rounded(area: R, radius: f32) -> D2D1_ROUNDED_RECT {
    let radius = radius.min(area.w / 2.0).min(area.h / 2.0).max(0.0);
    D2D1_ROUNDED_RECT {
        rect: area.into(),
        radiusX: radius,
        radiusY: radius,
    }
}
