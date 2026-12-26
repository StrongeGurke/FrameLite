//! Prepares a video for the player, once. Runs in a short-lived process of its own.

use std::path::Path;

use windows::Win32::Media::MediaFoundation::*;
use windows::core::{HSTRING, Result};

use crate::desktop::Rect;
use crate::frames::{Format, Writer};
use crate::library;
use crate::video::{self, Gpu, SECOND};

/// Turns `source` into the version the player plays. The original is left untouched.
pub fn run(source: &Path, dest: &Path, monitors: &[Rect], max_fps: u32) -> Result<()> {
    let encoded = dest.with_extension("tmp.mp4");
    let partial = dest.with_extension("tmp");
    // Rename only when done: an interrupted run never leaves a broken file in the cache.
    let result = convert(source, &encoded, monitors, max_fps)
        .and_then(|()| unpack(&encoded, &partial))
        .and_then(|()| std::fs::rename(&partial, dest).map_err(Into::into));
    library::trim_cache(dest);
    let _ = std::fs::remove_file(&encoded);
    let _ = std::fs::remove_file(&partial);
    result
}

/// Takes the finished H.264 frames out of the MP4 file without decoding them.
fn unpack(encoded: &Path, dest: &Path) -> Result<()> {
    // SAFETY: ordinary COM calls; `data` is valid until `Unlock`.
    unsafe {
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(encoded), None)?;
        let kind = reader.GetNativeMediaType(video::VIDEO_STREAM, 0)?;
        reader.SetCurrentMediaType(video::VIDEO_STREAM, None, &kind)?;
        let (width, height) = video::pair(&kind, &MF_MT_FRAME_SIZE).ok_or(MF_E_INVALIDMEDIATYPE)?;
        let (num, den) = video::pair(&kind, &MF_MT_FRAME_RATE).ok_or(MF_E_INVALIDMEDIATYPE)?;
        // Some encoders put SPS and PPS only here; the decoder needs them before the first frame.
        let mut parameters = vec![0u8; kind.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)? as usize];
        kind.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut parameters, None)?;

        let mut writer = Writer::new(dest)?;
        let mut frame = Vec::new();
        while let Some((_, sample)) = video::read(&reader)? {
            let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut data, mut len) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut data, None, Some(&mut len))?;
            frame.clear();
            if key {
                frame.extend_from_slice(&parameters);
            }
            frame.extend_from_slice(std::slice::from_raw_parts(data, len as usize));
            buffer.Unlock()?;
            writer.push(&frame, key)?;
        }
        let millifps = (u64::from(num) * 1000 / u64::from(den.max(1))) as u32;
        writer.finish(Format {
            width,
            height,
            millifps,
        })?;
    }
    Ok(())
}

fn convert(source: &Path, dest: &Path, monitors: &[Rect], max_fps: u32) -> Result<()> {
    let gpu = Gpu::new()?;
    let (reader, info, (width, height)) = video::open(source, &gpu, monitors, &MFVideoFormat_NV12)?;
    let step = video::frame_step(info.fps, max_fps);
    let fps = info.fps / f64::from(step);
    // Generous: 0.25 bits per pixel and frame, about 12 Mbit/s for 1080p at 24 FPS.
    let bitrate = (f64::from(width) * f64::from(height) * fps * 0.25) as u32;
    let frame_time = (SECOND as f64 / fps) as i64;

    // SAFETY: ordinary COM calls on live objects.
    unsafe {
        let attrs = video::attributes(3)?;
        attrs.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &gpu.manager)?;
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(dest), None, &attrs)?;

        let encoded = MFCreateMediaType()?;
        encoded.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        encoded.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        encoded.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        encoded.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        encoded.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        encoded.SetUINT64(
            &MF_MT_FRAME_SIZE,
            u64::from(width) << 32 | u64::from(height),
        )?;
        let rate = (fps * 1000.0).round() as u64;
        encoded.SetUINT64(&MF_MT_FRAME_RATE, rate << 32 | 1000)?;
        encoded.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
        let stream = writer.AddStream(&encoded)?;

        // Without B-frames and with one reference frame the decoder later needs hardly any buffers.
        let tuning = video::attributes(4)?;
        tuning.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0)?;
        tuning.SetUINT32(&CODECAPI_AVEncVideoMaxNumRefFrame, 1)?;
        tuning.SetUINT32(&CODECAPI_AVEncMPVGOPSize, (fps * 2.0) as u32)?;
        writer.SetInputMediaType(
            stream,
            &reader.GetCurrentMediaType(video::VIDEO_STREAM)?,
            &tuning,
        )?;

        writer.BeginWriting()?;
        let (mut count, mut written) = (0u32, 0i64);
        while let Some((_, sample)) = video::read(&reader)? {
            if count % step == 0 {
                sample.SetSampleTime(written * frame_time)?;
                sample.SetSampleDuration(frame_time)?;
                writer.WriteSample(stream, &sample)?;
                written += 1;
            }
            count += 1;
        }
        writer.Finalize()?;
    }
    Ok(())
}
