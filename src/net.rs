//! Loading files over HTTPS with the network functions of Windows.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Networking::WinHttp::*;
use windows::core::{Error, HSTRING, PCWSTR, Result, w};

/// Without an answer for this long, the attempt is over.
const TIMEOUT_MS: i32 = 15_000;
/// Many times what we expect; only stops an endless answer.
const SIZE_LIMIT: usize = 64 << 20;

struct Handle(*mut c_void);

// SAFETY: WinHTTP handles may be used from any thread.
unsafe impl Send for Handle {}
// SAFETY: as above; WinHTTP locks internally.
unsafe impl Sync for Handle {}

impl Handle {
    /// Must be called right after the function that returned `raw`.
    fn new(raw: *mut c_void) -> Result<Self> {
        if raw.is_null() {
            return Err(Error::from_win32());
        }
        Ok(Self(raw))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: a valid handle that only we own.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

pub struct Answer {
    pub status: u32,
    pub body: Vec<u8>,
}

/// Loads an `https://` address, or only its first `limit` bytes if the server can do that.
/// WinHTTP checks the certificate, uses the proxy settings of Windows and follows redirects, but
/// never to an unencrypted address.
pub fn get(url: &str, limit: Option<usize>) -> std::result::Result<Answer, String> {
    let (host, path) = split(url).ok_or("This is not a secure address.")?;
    request(host, path, limit).map_err(|e| {
        let code = e.code().0 & 0xffff;
        format!("Connection error {code}")
    })
}

/// Like `get`, but everything except a complete file is an error.
pub fn file(url: &str) -> std::result::Result<Vec<u8>, String> {
    let answer = get(url, None)?;
    match answer.status {
        200 => Ok(answer.body),
        status => Err(format!("The server answered with error {status}.")),
    }
}

fn split(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let at = rest.find('/').unwrap_or(rest.len());
    let (host, path) = rest.split_at(at);
    (!host.is_empty()).then_some((host, if path.is_empty() { "/" } else { path }))
}

/// One session for the whole process, so connections are reused.
fn session() -> Result<&'static Handle> {
    static SESSION: OnceLock<Handle> = OnceLock::new();
    if let Some(session) = SESSION.get() {
        return Ok(session);
    }
    let none = PCWSTR::null();
    // SAFETY: the texts are static.
    let new = unsafe {
        let new = Handle::new(WinHttpOpen(
            w!("FrameLite"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            none,
            none,
            0,
        ))?;
        WinHttpSetTimeouts(new.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS)?;
        new
    };
    Ok(SESSION.get_or_init(|| new))
}

fn request(host: &str, path: &str, limit: Option<usize>) -> Result<Answer> {
    const HTTPS: u16 = 443;
    let session = session()?;
    // SAFETY: all texts and buffers live through the calls; the handles close in reverse order.
    unsafe {
        let none = PCWSTR::null();
        let connection = WinHttpConnect(session.0, &HSTRING::from(host), HTTPS, 0);
        let connection = Handle::new(connection)?;
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            &HSTRING::from(path),
            none,
            none,
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        let range: Vec<u16> = limit
            .map(|limit| format!("Range: bytes=0-{}", limit - 1))
            .unwrap_or_default()
            .encode_utf16()
            .collect();
        let headers = (!range.is_empty()).then_some(&range[..]);
        WinHttpSendRequest(request.0, headers, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;

        let mut status = 0u32;
        let mut size = size_of_val(&status) as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            none,
            Some((&raw mut status).cast()),
            &mut size,
            std::ptr::null_mut(),
        )?;

        let mut body = Vec::new();
        let mut buffer = vec![0u8; 64 << 10];
        while body.len() < SIZE_LIMIT {
            let mut read = 0;
            let room = buffer.len() as u32;
            WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), room, &mut read)?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..read as usize]);
        }
        Ok(Answer { status, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_encrypted_addresses_are_accepted() {
        assert_eq!(split("https://a.b/c?d=/e"), Some(("a.b", "/c?d=/e")));
        assert_eq!(split("https://a.b"), Some(("a.b", "/")));
        for wrong in ["http://a.b/c", "file:///c:/x", "https://", "a.b/c", ""] {
            assert_eq!(split(wrong), None, "{wrong}");
        }
    }
}
