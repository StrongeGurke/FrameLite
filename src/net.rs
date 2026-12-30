//! Loading files over HTTPS with the network functions of Windows.

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;

use windows::Win32::Networking::WinHttp::*;
use windows::core::{Error, HSTRING, PCWSTR, Result, w};

/// Without an answer for this long, the attempt is over.
const TIMEOUT_MS: i32 = 15_000;
/// Many times what we expect; only stops an endless answer.
const SIZE_LIMIT: usize = 128 << 20;
/// The same for videos that are written to a file.
const FILE_LIMIT: u64 = 4 << 30;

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

/// Loads a large file straight to `dest`. `progress` gets the bytes so far and the size, if the
/// server says it. Nothing is left behind if it fails.
pub fn download(
    url: &str,
    dest: &Path,
    mut progress: impl FnMut(u64, Option<u64>),
) -> std::result::Result<(), String> {
    let (host, path) = split(url).ok_or("This is not a secure address.")?;
    let broken = |e: Error| format!("Connection error {}", e.code().0 & 0xffff);
    let request = open(host, path, None).map_err(broken)?;
    let status = request.status().map_err(broken)?;
    if status != 200 {
        return Err(format!("The server answered with error {status}."));
    }
    let size = request.length();
    let part = dest.with_extension("part");
    let mut write = || -> std::result::Result<(), String> {
        let disk = |e: std::io::Error| format!("The file could not be written. {e}");
        let mut file = File::create(&part).map_err(disk)?;
        let mut buffer = vec![0u8; 256 << 10];
        let mut done = 0;
        loop {
            let read = request.read(&mut buffer).map_err(broken)?;
            if read == 0 {
                break;
            }
            done += read as u64;
            if done > FILE_LIMIT {
                return Err("The file is too large.".to_owned());
            }
            file.write_all(&buffer[..read]).map_err(disk)?;
            progress(done, size);
        }
        if size.is_some_and(|size| done != size) {
            return Err("The download was cut off. Please try again.".to_owned());
        }
        drop(file);
        fs::rename(&part, dest).map_err(disk)
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&part);
    })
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

/// An answer whose headers have arrived. The fields close in this order.
struct Request {
    handle: Handle,
    _connection: Handle,
}

impl Request {
    fn status(&self) -> Result<u32> {
        let mut status = 0u32;
        let mut size = size_of_val(&status) as u32;
        // SAFETY: the buffer is writable and `size` long.
        unsafe {
            WinHttpQueryHeaders(
                self.handle.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&raw mut status).cast()),
                &mut size,
                std::ptr::null_mut(),
            )?;
        }
        Ok(status)
    }

    /// Read as text: a number would end at 4 GB.
    fn length(&self) -> Option<u64> {
        let mut text = [0u16; 24];
        let mut size = size_of_val(&text) as u32;
        // SAFETY: as above.
        unsafe {
            WinHttpQueryHeaders(
                self.handle.0,
                WINHTTP_QUERY_CONTENT_LENGTH,
                PCWSTR::null(),
                Some(text.as_mut_ptr().cast()),
                &mut size,
                std::ptr::null_mut(),
            )
        }
        .ok()?;
        String::from_utf16_lossy(&text[..size as usize / 2])
            .parse()
            .ok()
    }

    /// 0 means the end.
    fn read(&self, buffer: &mut [u8]) -> Result<usize> {
        let mut read = 0;
        let room = buffer.len() as u32;
        // SAFETY: `buffer` is writable and `room` long.
        unsafe {
            WinHttpReadData(self.handle.0, buffer.as_mut_ptr().cast(), room, &mut read)?;
        }
        Ok(read as usize)
    }
}

fn open(host: &str, path: &str, limit: Option<usize>) -> Result<Request> {
    const HTTPS: u16 = 443;
    let session = session()?;
    // SAFETY: all texts and buffers live through the calls.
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
        Ok(Request {
            handle: request,
            _connection: connection,
        })
    }
}

fn request(host: &str, path: &str, limit: Option<usize>) -> Result<Answer> {
    let request = open(host, path, limit)?;
    let status = request.status()?;
    let mut body = Vec::new();
    let mut buffer = vec![0u8; 64 << 10];
    while body.len() < SIZE_LIMIT {
        let read = request.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..read]);
    }
    Ok(Answer { status, body })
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
