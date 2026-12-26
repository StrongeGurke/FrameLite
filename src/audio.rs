//! The sound of a wallpaper. Only exists while the volume is above zero, because it needs threads
//! and buffers of its own.

use std::path::Path;

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{BSTR, Result, implement};

use crate::video;

/// The engine insists on telling someone what it does.
#[implement(IMFMediaEngineNotify)]
struct Nobody;

impl IMFMediaEngineNotify_Impl for Nobody_Impl {
    fn EventNotify(&self, _: u32, _: usize, _: u32) -> Result<()> {
        Ok(())
    }
}

pub struct Audio {
    engine: IMFMediaEngine,
}

impl Audio {
    /// Plays the sound of `video` in a loop. A video without sound simply stays silent.
    pub fn new(video: &Path, volume: u32) -> Result<Self> {
        // SAFETY: ordinary COM calls on live objects.
        unsafe {
            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let attrs = video::attributes(1)?;
            let nobody: IMFMediaEngineNotify = Nobody.into();
            attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &nobody)?;
            let audio_only = MF_MEDIA_ENGINE_AUDIOONLY.0 as u32;
            let engine = factory.CreateInstance(audio_only, &attrs)?;
            let audio = Self { engine };
            audio.engine.SetLoop(true)?;
            audio.set_volume(volume);
            audio
                .engine
                .SetSource(&BSTR::from(video.as_os_str().to_string_lossy().as_ref()))?;
            Ok(audio)
        }
    }

    pub fn set_volume(&self, volume: u32) {
        // Loudness is perceived roughly as the square.
        let volume = (f64::from(volume) / 100.0).powi(2);
        // SAFETY: ordinary COM call.
        unsafe {
            let _ = self.engine.SetVolume(volume);
        }
    }

    /// Continues at `seconds`, where the picture is.
    pub fn play(&self, seconds: f64) {
        // SAFETY: ordinary COM calls; they only take effect once the file is open.
        unsafe {
            if (self.engine.GetCurrentTime() - seconds).abs() > 0.15 {
                let _ = self.engine.SetCurrentTime(seconds);
            }
            let _ = self.engine.Play();
        }
    }

    pub fn pause(&self) {
        // SAFETY: ordinary COM call.
        unsafe {
            let _ = self.engine.Pause();
        }
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        // SAFETY: ordinary COM call; ends the threads of the engine.
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}
