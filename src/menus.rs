//! Coloring the parts that Windows draws itself: menus and the file dialog.

use windows::Win32::Foundation::FARPROC;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCSTR, w};

/// People who need high contrast have chosen their own colors, and those win.
fn high_contrast() -> bool {
    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: `contrast` is complete and writable.
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some((&raw mut contrast).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    contrast.dwFlags.contains(HCF_HIGHCONTRASTON)
}

/// Windows has offered this since 2018, but only by number.
fn uxtheme(ordinal: usize) -> FARPROC {
    // SAFETY: a number instead of a name is allowed; the library stays loaded.
    unsafe {
        let library = LoadLibraryW(w!("uxtheme.dll")).ok()?;
        GetProcAddress(library, PCSTR(ordinal as *const u8))
    }
}

pub fn color(dark: bool) {
    const FORCE_DARK: i32 = 2;
    const FORCE_LIGHT: i32 = 3;
    // SAFETY: SetPreferredAppMode(int) and FlushMenuThemes().
    unsafe {
        if let (Some(set), Some(flush)) = (uxtheme(135), uxtheme(136)) {
            let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set);
            let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
            set(if dark && !high_contrast() {
                FORCE_DARK
            } else {
                FORCE_LIGHT
            });
            flush();
        }
    }
}
