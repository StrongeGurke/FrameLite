//! Loading preview pictures in the background.
//!
//! Workshop previews are mostly animated GIFs of about 1 MB. For the overview only the first image is
//! loaded, about a tenth of the file; the rest follows when someone points at it.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, HICON, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW,
};
use windows::core::{Error, HSTRING, Interface, PCWSTR, Result};

use super::Event;
use super::draw::{Canvas, Picture, Pixels};
use super::shell::Teller;
use crate::desktop::Rect;
use crate::net;
use crate::video::{self, Gpu, SECOND};

/// Where a picture comes from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// The same thumbnail that Explorer shows.
    Video(PathBuf),
    Web(String),
}

/// Large enough for a card on a screen with 200 % scaling.
const LARGEST: u32 = 640;
const WORKERS: usize = 4;
/// Beyond that, requests for what has long been scrolled past are dropped.
const LONGEST_QUEUE: usize = 80;
/// Of graphics memory; what has not been seen for the longest time goes first.
const MOST_BYTES: usize = 96 << 20;

type Queue = Arc<(Mutex<VecDeque<Source>>, Condvar)>;

enum Slot {
    Loading,
    Ready {
        picture: Picture,
        since: f64,
        used: u64,
    },
    /// Try again after this time.
    Failed(f64),
}

pub struct Pictures {
    slots: HashMap<Source, Slot>,
    queue: Queue,
    teller: Teller,
    working: bool,
    uses: u64,
}

impl Pictures {
    pub fn new(teller: Teller) -> Self {
        Self {
            slots: HashMap::new(),
            queue: Queue::default(),
            teller,
            working: false,
            uses: 0,
        }
    }

    /// The picture and since when it has been there. Loads it if necessary.
    pub fn get(&mut self, source: &Source, now: f64) -> Option<(&Picture, f64)> {
        self.uses += 1;
        let wanted = match self.slots.get(source) {
            None => true,
            Some(Slot::Failed(until)) => now > *until,
            Some(_) => false,
        };
        if wanted {
            self.request(source.clone());
        }
        match self.slots.get_mut(source)? {
            Slot::Ready {
                picture,
                since,
                used,
            } => {
                *used = self.uses;
                Some((picture, *since))
            }
            _ => None,
        }
    }

    fn request(&mut self, source: Source) {
        if !self.working {
            self.working = true;
            for _ in 0..WORKERS {
                let (queue, teller) = (self.queue.clone(), self.teller.clone());
                thread::spawn(move || work(&queue, &teller));
            }
        }
        self.slots.insert(source.clone(), Slot::Loading);
        let (queue, bell) = &*self.queue;
        let mut queue = queue.lock().unwrap();
        queue.push_back(source);
        if queue.len() > LONGEST_QUEUE
            && let Some(old) = queue.pop_front()
        {
            self.slots.remove(&old);
        }
        bell.notify_one();
    }

    pub fn arrived(&mut self, canvas: &Canvas, source: Source, pixels: Option<&Pixels>, now: f64) {
        const RETRY: f64 = 10.0;
        let picture = pixels.and_then(|p| canvas.upload(p).ok());
        let slot = match picture {
            Some(picture) => Slot::Ready {
                picture,
                since: now,
                used: self.uses,
            },
            None => Slot::Failed(now + RETRY),
        };
        self.slots.insert(source, slot);
        self.tidy();
    }

    fn tidy(&mut self) {
        let mut sizes: Vec<_> = self
            .slots
            .iter()
            .filter_map(|(source, slot)| match slot {
                Slot::Ready { picture, used, .. } => {
                    let bytes = picture.w as usize * picture.h as usize * 4;
                    Some((*used, bytes, source.clone()))
                }
                _ => None,
            })
            .collect();
        let mut total: usize = sizes.iter().map(|s| s.1).sum();
        sizes.sort_by_key(|s| s.0);
        for (_, bytes, source) in sizes {
            if total <= MOST_BYTES {
                break;
            }
            total -= bytes;
            self.slots.remove(&source);
        }
    }

    /// The graphics device is a new one; everything on the old one is lost.
    pub fn clear(&mut self) {
        self.slots.retain(|_, slot| matches!(slot, Slot::Loading));
    }
}

/// The newest request comes first: that is what is on screen right now.
fn work(queue: &Queue, teller: &Teller) {
    // SAFETY: once per thread, before any other COM call.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    loop {
        let source = {
            let (queue, bell) = &**queue;
            let mut queue = queue.lock().unwrap();
            loop {
                if let Some(source) = queue.pop_back() {
                    break source;
                }
                queue = bell.wait(queue).unwrap();
            }
        };
        let pixels = match &source {
            Source::Video(path) => thumbnail(path).ok(),
            Source::Web(url) => preview(url),
        };
        if !teller.tell(Event::Picture(source, pixels)) {
            return;
        }
    }
}

// ---------------------------------------------------------------- Still pictures

fn thumbnail(path: &std::path::Path) -> Result<Pixels> {
    // Steam reports its folder with forward slashes, which the shell does not accept.
    let path = path.to_string_lossy().replace('/', "\\");
    // SAFETY: ordinary COM calls; the bitmap is deleted after its last use.
    unsafe {
        let item: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path), None::<&IBindCtx>)?;
        let size = SIZE {
            cx: LARGEST as i32,
            cy: LARGEST as i32 * 9 / 16,
        };
        let flags = SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK;
        // The first time, Windows may still be busy with the file.
        let bitmap = item.GetImage(size, flags).or_else(|_| {
            thread::sleep(Duration::from_millis(400));
            item.GetImage(size, flags)
        })?;
        let factory = imaging()?;
        let source =
            factory.CreateBitmapFromHBITMAP(bitmap, HPALETTE::default(), WICBitmapIgnoreAlpha);
        let pixels = source.and_then(|source| scaled(&factory, &source.cast()?, LARGEST));
        let _ = DeleteObject(bitmap.into());
        let mut pixels = pixels?;
        make_opaque(&mut pixels.data);
        Ok(pixels)
    }
}

/// The symbol of this program.
pub fn app_icon(size: i32) -> Option<Pixels> {
    // SAFETY: the icon is destroyed after its last use.
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let name = PCWSTR(1 as _);
        let flags = LR_DEFAULTCOLOR;
        let icon = LoadImageW(Some(module.into()), name, IMAGE_ICON, size, size, flags).ok()?;
        let icon = HICON(icon.0);
        let factory = imaging().ok();
        let pixels = factory.and_then(|factory| {
            let bitmap = factory.CreateBitmapFromHICON(icon).ok()?;
            scaled(&factory, &bitmap.cast().ok()?, LARGEST).ok()
        });
        let _ = DestroyIcon(icon);
        pixels
    }
}

fn make_opaque(data: &mut [u8]) {
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
}

fn preview(url: &str) -> Option<Pixels> {
    /// The first image of most previews fits in here.
    const START: usize = 96 << 10;
    let start = net::get(url, Some(START)).ok()?;
    let complete = start.body.len() < START || start.status == 200;
    if !complete {
        if let Some(gif) = Gif::parse(&start.body)
            && let Some(first) = gif.first_image(&start.body)
        {
            return decode(&first).ok();
        }
        return decode(&net::file(url).ok()?).ok();
    }
    matches!(start.status, 200 | 206).then(|| decode(&start.body).ok())?
}

fn imaging() -> Result<IWICImagingFactory> {
    // SAFETY: ordinary COM call.
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

fn decoder(factory: &IWICImagingFactory, data: &[u8]) -> Result<IWICBitmapDecoder> {
    // SAFETY: the stream copies nothing, but the callers keep `data` until the decoder is gone.
    unsafe {
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(data)?;
        factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
    }
}

fn decode(data: &[u8]) -> Result<Pixels> {
    let factory = imaging()?;
    let decoder = decoder(&factory, data)?;
    // SAFETY: ordinary COM call.
    let frame = unsafe { decoder.GetFrame(0)? };
    scaled(&factory, &frame.cast()?, LARGEST)
}

/// Converts to our pixel format, at most `largest` wide and high.
fn scaled(factory: &IWICImagingFactory, source: &IWICBitmapSource, largest: u32) -> Result<Pixels> {
    // SAFETY: ordinary COM calls; the buffer has the size that is passed along.
    unsafe {
        let (mut w, mut h) = (0, 0);
        source.GetSize(&mut w, &mut h)?;
        if w == 0 || h == 0 || w > 16_384 || h > 16_384 {
            return Err(Error::empty());
        }
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            source,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let mut source: IWICBitmapSource = converter.cast()?;
        let scale = f64::from(largest) / f64::from(w.max(h));
        if scale < 1.0 {
            let small = |v: u32| ((f64::from(v) * scale).round() as u32).max(1);
            (w, h) = (small(w), small(h));
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&source, w, h, WICBitmapInterpolationModeFant)?;
            source = scaler.cast()?;
        }
        let mut data = vec![0; w as usize * h as usize * 4];
        source.CopyPixels(std::ptr::null(), w * 4, &mut data)?;
        Ok(Pixels { w, h, data })
    }
}

// ---------------------------------------------------------------- Animated GIFs

/// Where the images are in a GIF file.
struct Gif {
    w: u32,
    h: u32,
    images: Vec<GifImage>,
}

struct GifImage {
    x: u32,
    y: u32,
    /// The end of its data in the file.
    end: usize,
    /// In hundredths of a second.
    delay: u32,
    /// What happens to it before the next one.
    disposal: u8,
}

impl Gif {
    /// Reads as far as the data goes. Images that are cut off are left out.
    fn parse(data: &[u8]) -> Option<Self> {
        let short = |at: usize| {
            let bytes = data.get(at..at + 2)?;
            Some(u32::from(u16::from_le_bytes([bytes[0], bytes[1]])))
        };
        let palette = |flags: u8| {
            if flags & 0x80 != 0 {
                3 << ((flags & 7) + 1)
            } else {
                0
            }
        };
        // Data comes in blocks with their length in front; an empty one ends it.
        let skip_blocks = |mut at: usize| {
            loop {
                let len = usize::from(*data.get(at)?);
                at += 1 + len;
                if len == 0 {
                    return Some(at);
                }
            }
        };
        if !data.starts_with(b"GIF8") {
            return None;
        }
        let (w, h) = (short(6)?, short(8)?);
        let mut at = 13 + palette(*data.get(10)?);
        let (mut delay, mut disposal) = (10, 0);
        let mut images = Vec::new();
        let mut next = || -> Option<bool> {
            match data.get(at)? {
                0x21 => {
                    if *data.get(at + 1)? == 0xf9 {
                        disposal = data.get(at + 3)? >> 2 & 7;
                        delay = short(at + 4)?;
                    }
                    at = skip_blocks(at + 2)?;
                }
                0x2c => {
                    let (x, y) = (short(at + 1)?, short(at + 3)?);
                    at = skip_blocks(at + 11 + palette(*data.get(at + 9)?))?;
                    images.push(GifImage {
                        x,
                        y,
                        end: at,
                        // Browsers agree that anything faster is a mistake.
                        delay: if delay < 2 { 10 } else { delay },
                        disposal,
                    });
                }
                _ => return Some(false),
            }
            Some(true)
        };
        while next() == Some(true) {}
        (w > 0 && h > 0).then_some(Self { w, h, images })
    }

    /// A complete GIF file with only the first image.
    fn first_image(&self, data: &[u8]) -> Option<Vec<u8>> {
        const TRAILER: u8 = 0x3b;
        let first = self.images.first()?;
        let mut file = data[..first.end].to_vec();
        file.push(TRAILER);
        Some(file)
    }
}

/// An animation: pictures of the same size and how many seconds each is shown.
pub type Clip = Vec<(Pixels, f64)>;

/// Loads the whole animation in the background and sends it as `Event::Clip`.
pub fn load_clip(url: String, teller: Teller) {
    thread::spawn(move || {
        // SAFETY: once per thread, before any other COM call.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let clip = net::file(&url).ok().and_then(|data| animation(&data).ok());
        teller.tell(Event::Clip(url, clip.unwrap_or_default()));
    });
}

fn animation(data: &[u8]) -> Result<Clip> {
    /// Of main memory; longer animations lose every other image.
    const MOST: usize = 72 << 20;
    let gif = Gif::parse(data).ok_or_else(Error::empty)?;
    if gif.images.len() < 2 || gif.w > 2048 || gif.h > 2048 {
        return Err(Error::empty());
    }
    let bytes = gif.w as usize * gif.h as usize * 4;
    let step = (bytes * gif.images.len()).div_ceil(MOST);
    let factory = imaging()?;
    let decoder = decoder(&factory, data)?;
    let mut canvas = vec![0u8; bytes];
    let mut clip: Clip = Vec::new();
    for (i, image) in gif.images.iter().enumerate() {
        // SAFETY: ordinary COM call.
        let frame = unsafe { decoder.GetFrame(i as u32)? };
        let part = scaled(&factory, &frame.cast()?, u32::MAX)?;
        let before = (image.disposal == 3).then(|| canvas.clone());
        gif.each_row(image, &part, |canvas_row, part_row| {
            for (to, from) in canvas[canvas_row]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(part.data[part_row].as_chunks::<4>().0)
            {
                // GIFs know only opaque and invisible.
                if from[3] != 0 {
                    to.copy_from_slice(from);
                }
            }
        });
        let seconds = f64::from(image.delay) / 100.0;
        if i % step == 0 {
            let pixels = Pixels {
                w: gif.w,
                h: gif.h,
                data: canvas.clone(),
            };
            clip.push((pixels, seconds));
        } else if let Some(last) = clip.last_mut() {
            last.1 += seconds;
        }
        if let Some(before) = before {
            canvas = before;
        } else if image.disposal == 2 {
            gif.each_row(image, &part, |canvas_row, _| canvas[canvas_row].fill(0));
        }
    }
    Ok(clip)
}

impl Gif {
    /// Calls `f` with the matching parts of the whole picture and of `part`, row by row.
    fn each_row(
        &self,
        image: &GifImage,
        part: &Pixels,
        mut f: impl FnMut(std::ops::Range<usize>, std::ops::Range<usize>),
    ) {
        let width = part.w.min(self.w.saturating_sub(image.x)) as usize * 4;
        for y in 0..part.h.min(self.h.saturating_sub(image.y)) {
            let to = ((image.y + y) * self.w + image.x) as usize * 4;
            let from = (y * part.w) as usize * 4;
            f(to..to + width, from..from + width);
        }
    }
}

// ---------------------------------------------------------------- Moving videos

/// Plays a video from this PC without sound, for as long as this exists.
pub struct Live {
    frames: Receiver<Pixels>,
    stop: Arc<AtomicBool>,
}

impl Live {
    pub fn new(path: PathBuf, width: u32, teller: Teller) -> Self {
        let (sender, frames) = sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        thread::spawn(move || {
            // A preview is not worth an error message; the still picture simply stays.
            let _ = play(&path, width, &sender, &stopped, &teller);
        });
        Self { frames, stop }
    }

    /// The newest picture since the last call.
    pub fn next(&self) -> Option<Pixels> {
        self.frames.try_iter().last()
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

fn play(
    path: &std::path::Path,
    width: u32,
    frames: &SyncSender<Pixels>,
    stop: &AtomicBool,
    teller: &Teller,
) -> Result<()> {
    crate::start_media()?;
    let gpu = Gpu::new()?;
    let size = Rect {
        x: 0,
        y: 0,
        w: width as i32,
        h: width as i32 * 9 / 16,
    };
    let (reader, _, (w, h)) = video::open(path, &gpu, &[size], &MFVideoFormat_RGB32)?;
    let mut start = Instant::now();
    while !stop.load(Relaxed) {
        let Some((time, sample)) = video::read(&reader)? else {
            // Back to the beginning: format "100 ns units", position 0.
            // SAFETY: ordinary COM call; the empty GUID stands for the usual time format.
            unsafe {
                let zero = 0i64.into();
                reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &zero)?;
            }
            start = Instant::now();
            continue;
        };
        let at = start + Duration::from_secs_f64(time.max(0) as f64 / SECOND as f64);
        let wait = at.saturating_duration_since(Instant::now());
        // Late? Then this one is not worth copying.
        if wait.is_zero() && at.elapsed() > Duration::from_millis(60) {
            continue;
        }
        let pixels = copy(&sample, w, h)?;
        thread::sleep(wait.min(Duration::from_secs(1)));
        // Waits while the window has not taken the last one.
        if stop.load(Relaxed) || frames.send(pixels).is_err() || !teller.tell(Event::Frame) {
            break;
        }
    }
    Ok(())
}

fn copy(sample: &IMFSample, w: u32, h: u32) -> Result<Pixels> {
    let row = w as usize * 4;
    let mut data = vec![0u8; row * h as usize];
    // SAFETY: `first` points to the top row and `pitch` leads to the next one until `Unlock2D`.
    unsafe {
        let buffer: IMF2DBuffer = sample.GetBufferByIndex(0)?.cast()?;
        let (mut first, mut pitch) = (std::ptr::null_mut(), 0);
        buffer.Lock2D(&mut first, &mut pitch)?;
        for (y, to) in data.chunks_exact_mut(row).enumerate() {
            let from = first.offset(pitch as isize * y as isize);
            std::ptr::copy_nonoverlapping(from, to.as_mut_ptr(), row);
        }
        buffer.Unlock2D()?;
    }
    make_opaque(&mut data);
    Ok(Pixels { w, h, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2 x 1 pixels, palette black and white. First image: both white. Second: the right one black,
    /// shown for 0.5 s.
    const GIF: &[u8] = &[
        b'G', b'I', b'F', b'8', b'9', b'a', 2, 0, 1, 0, 0x80, 0, 0, 0, 0, 0, 255, 255, 255, //
        0x21, 0xf9, 4, 4, 0, 0, 0, 0, //
        0x2c, 0, 0, 0, 0, 2, 0, 1, 0, 0, 2, 2, 0x4c, 0x0a, 0, //
        0x21, 0xf9, 4, 4, 50, 0, 0, 0, //
        0x2c, 1, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 0x01, 0, 0x3b,
    ];

    fn colors(pixels: &Pixels) -> Vec<u8> {
        pixels
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[0])
            .collect()
    }

    #[test]
    fn the_first_image_is_found_in_the_beginning_of_the_file() {
        // SAFETY: once per thread.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        // Everything up to somewhere in the second image.
        let start = &GIF[..GIF.len() - 6];
        let gif = Gif::parse(start).unwrap();
        assert_eq!((gif.w, gif.h, gif.images.len()), (2, 1, 1));
        let first = decode(&gif.first_image(start).unwrap()).unwrap();
        assert_eq!(colors(&first), [255, 255]);
        assert!(Gif::parse(&GIF[..30]).unwrap().images.is_empty());
        assert!(Gif::parse(b"\x89PNG").is_none());
        assert!(Gif::parse(b"").is_none());
    }

    #[test]
    fn animations_are_put_together() {
        // SAFETY: once per thread.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let clip = animation(GIF).unwrap();
        assert_eq!(clip.len(), 2);
        assert_eq!(colors(&clip[0].0), [255, 255]);
        assert_eq!(colors(&clip[1].0), [255, 0]);
        // A missing time counts as 0.1 s.
        assert_eq!([clip[0].1, clip[1].1], [0.1, 0.5]);
    }
}
