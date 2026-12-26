//! GPU device, reading video files, and suitable picture sizes.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::core::{GUID, HSTRING, Interface, Result};

use crate::desktop::Rect;

pub const VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
/// Media Foundation counts time in units of 100 ns.
pub const SECOND: i64 = 10_000_000;

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub manager: IMFDXGIDeviceManager,
}

impl Gpu {
    pub fn new() -> Result<Self> {
        let (mut device, mut context) = (None, None);
        // SAFETY: output pointers are valid. No internal driver threads: we draw next to nothing.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT
                    | D3D11_CREATE_DEVICE_BGRA_SUPPORT
                    | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let (device, context) = (device.unwrap(), context.unwrap());
            // The decoder uses the same device from its own threads.
            let _ = device
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true);
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.unwrap();
            manager.ResetDevice(&device, token)?;
            Ok(Self {
                device,
                context,
                manager,
            })
        }
    }
}

pub fn attributes(count: u32) -> Result<IMFAttributes> {
    let mut attrs = None;
    // SAFETY: the output pointer is valid.
    unsafe { MFCreateAttributes(&mut attrs, count)? };
    Ok(attrs.unwrap())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
}

/// Opens `path` with the GPU decoder. Media Foundation scales the frames down on the way to the
/// size that is enough for `monitors`, and delivers them as `format`.
pub fn open(
    path: &Path,
    gpu: &Gpu,
    monitors: &[Rect],
    format: &GUID,
) -> Result<(IMFSourceReader, Info, (u32, u32))> {
    // SAFETY: ordinary COM calls on live objects.
    unsafe {
        let attrs = attributes(3)?;
        attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &gpu.manager)?;
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path), &attrs)?;
        // Do not even read audio tracks.
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(VIDEO_STREAM, true)?;

        let native = reader.GetNativeMediaType(VIDEO_STREAM, 0)?;
        let (width, height) = pair(&native, &MF_MT_FRAME_SIZE).ok_or(MF_E_INVALIDMEDIATYPE)?;
        let fps = match pair(&native, &MF_MT_FRAME_RATE) {
            Some((n, d)) if n > 0 && d > 0 => f64::from(n) / f64::from(d),
            _ => 30.0,
        };
        let info = Info { width, height, fps };
        let (w, h) = target_size(info, monitors);

        let wanted = MFCreateMediaType()?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, format)?;
        wanted.SetUINT64(&MF_MT_FRAME_SIZE, u64::from(w) << 32 | u64::from(h))?;
        reader.SetCurrentMediaType(VIDEO_STREAM, None, &wanted)?;
        Ok((reader, info, (w, h)))
    }
}

pub fn pair(kind: &IMFMediaType, key: &GUID) -> Option<(u32, u32)> {
    // SAFETY: query only.
    let packed = unsafe { kind.GetUINT64(key) }.ok()?;
    Some(((packed >> 32) as u32, packed as u32))
}

/// A decoded frame and its time, `None` at the end of the video.
pub fn read(reader: &IMFSourceReader) -> Result<Option<(i64, IMFSample)>> {
    loop {
        let (mut flags, mut time, mut sample) = (0, 0, None);
        // SAFETY: output pointers are valid; without a callback the call blocks until a frame is ready.
        unsafe {
            reader.ReadSample(
                VIDEO_STREAM,
                0,
                None,
                Some(&mut flags),
                Some(&mut time),
                Some(&mut sample),
            )?;
        }
        if let Some(sample) = sample {
            return Ok(Some((time, sample)));
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Ok(None);
        }
    }
}

/// Only every n-th frame is shown, so that there are at most `max_fps` per second; this is n.
pub fn frame_step(fps: f64, max_fps: u32) -> u32 {
    (fps / (f64::from(max_fps) * 1.05)).ceil().max(1.0) as u32
}

/// The smallest picture size that still fills every monitor. Never larger than the video.
pub fn target_size(info: Info, monitors: &[Rect]) -> (u32, u32) {
    let scale = monitors
        .iter()
        .map(|m| cover(info.width, info.height, *m))
        .fold(0.0, f64::max);
    let scale = if scale <= 0.0 { 1.0 } else { scale.min(1.0) };
    // The encoder requires even dimensions.
    let even = |v: u32| ((f64::from(v) * scale / 2.0).round() as u32 * 2).max(2);
    (even(info.width), even(info.height))
}

/// Factor by which a picture fills `area` completely; whatever sticks out is cropped.
pub fn cover(width: u32, height: u32, area: Rect) -> f64 {
    (f64::from(area.w) / f64::from(width)).max(f64::from(area.h) / f64::from(height))
}

/// Where the prepared version is stored. If the video or the monitors change, so does the name.
pub fn cached_path(source: &Path, monitors: &[Rect], max_fps: u32) -> Option<PathBuf> {
    let meta = std::fs::metadata(source).ok()?;
    let changed = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    // Only the largest width and height decide the picture size, see `target_size`.
    let width = monitors.iter().map(|m| m.w).max().unwrap_or(0);
    let height = monitors.iter().map(|m| m.h).max().unwrap_or(0);
    let source = crate::library::normalized(source);
    let mut key = format!("{source}|{}|{changed}|[({width}, {height})]", meta.len());
    // Without an addition for 30, videos prepared by older versions stay valid.
    if max_fps != 30 {
        key += &format!("|{max_fps}");
    }
    // FNV-1a: stable across program versions, unlike the hasher in std.
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    Some(crate::library::cache_dir().join(format!("{hash:016x}.flite")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FHD: Rect = Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    };

    fn info(width: u32, height: u32, fps: f64) -> Info {
        Info { width, height, fps }
    }

    #[test]
    fn target_covers_the_largest_monitor_and_never_upscales() {
        assert_eq!(
            target_size(info(3840, 2160, 24.0), &[FHD, FHD]),
            (1920, 1080)
        );
        assert_eq!(target_size(info(3840, 1080, 30.0), &[FHD]), (3840, 1080));
        assert_eq!(target_size(info(1280, 720, 30.0), &[FHD]), (1280, 720));
        let qhd = Rect {
            w: 2560,
            h: 1440,
            ..FHD
        };
        assert_eq!(
            target_size(info(3840, 2160, 24.0), &[FHD, qhd]),
            (2560, 1440)
        );
        assert_eq!(target_size(info(3840, 2160, 24.0), &[]), (3840, 2160));
        assert_eq!(target_size(info(853, 480, 24.0), &[FHD]), (854, 480));
    }

    #[test]
    fn frame_step_keeps_to_the_limit() {
        let steps = |fps: [f64; 5], max| fps.map(|f| frame_step(f, max));
        assert_eq!(
            steps([24.0, 29.97, 30.0, 59.94, 120.0], 30),
            [1, 1, 1, 2, 4]
        );
        assert_eq!(steps([24.0, 50.0, 60.0, 59.94, 120.0], 60), [1, 1, 1, 1, 2]);
    }

    #[test]
    fn cache_name_ignores_spelling_and_smaller_monitors() {
        let dir = std::env::temp_dir().join(format!("frame-lite-{}-name", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Video.mp4");
        std::fs::write(&file, b"x").unwrap();
        let name = cached_path(&file, &[FHD], 30);
        assert!(name.is_some());

        let slashes = PathBuf::from(file.to_string_lossy().replace('\\', "/").to_uppercase());
        assert_eq!(cached_path(&slashes, &[FHD], 30), name);
        let small = Rect {
            w: 1280,
            h: 720,
            ..FHD
        };
        assert_eq!(cached_path(&file, &[small, FHD], 30), name);
        let large = Rect {
            w: 2560,
            h: 1440,
            ..FHD
        };
        assert_ne!(cached_path(&file, &[FHD, large], 30), name);
        assert_ne!(cached_path(&file, &[FHD], 60), name);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
