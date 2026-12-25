//! The cache format: all H.264 frames back to back, then their sizes and the picture format.
//!
//! This way the player needs neither demuxer nor seeking. Frame N is at a known position, and
//! after the last one simply comes the first again, which is always a key frame.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::FileExt;
use std::path::Path;

const MAGIC: &[u8; 8] = b"FLITE\0\0\x01";
/// The top bit of a size entry marks a key frame.
const KEY: u32 = 1 << 31;
const HEADER: u64 = 8 + 4 * 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub width: u32,
    pub height: u32,
    /// Frames per second times 1000.
    pub millifps: u32,
}

pub struct Writer {
    file: BufWriter<File>,
    entries: Vec<u32>,
}

impl Writer {
    pub fn new(path: &Path) -> io::Result<Self> {
        Ok(Self {
            file: BufWriter::new(File::create(path)?),
            entries: Vec::new(),
        })
    }

    pub fn push(&mut self, data: &[u8], key: bool) -> io::Result<()> {
        self.entries
            .push(data.len() as u32 | if key { KEY } else { 0 });
        self.file.write_all(data)
    }

    /// Appends the table and the footer: only now are all sizes known.
    pub fn finish(mut self, format: Format) -> io::Result<()> {
        if self.entries.first().is_none_or(|e| e & KEY == 0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "does not start with a key frame",
            ));
        }
        for entry in &self.entries {
            self.file.write_all(&entry.to_le_bytes())?;
        }
        for value in [
            self.entries.len() as u32,
            format.width,
            format.height,
            format.millifps,
        ] {
            self.file.write_all(&value.to_le_bytes())?;
        }
        self.file.write_all(MAGIC)?;
        self.file.flush()
    }
}

pub struct Frames {
    file: File,
    pub format: Format,
    /// Start of every frame, plus the end of the last one.
    offsets: Vec<u32>,
    keys: Vec<u32>,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "damaged cache file")
}

impl Frames {
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let size = file.seek(SeekFrom::End(0))?;
        let mut tail = [0u8; HEADER as usize];
        file.seek(SeekFrom::Start(
            size.checked_sub(HEADER).ok_or_else(invalid)?,
        ))?;
        file.read_exact(&mut tail)?;
        let value = |i: usize| u32::from_le_bytes(tail[i * 4..i * 4 + 4].try_into().unwrap());
        let (count, format) = (
            value(0),
            Format {
                width: value(1),
                height: value(2),
                millifps: value(3),
            },
        );
        if &tail[16..] != MAGIC || count == 0 || format.millifps == 0 {
            return Err(invalid());
        }
        let table_size = u64::from(count) * 4;
        let table_at = size.checked_sub(HEADER + table_size).ok_or_else(invalid)?;
        let mut table = vec![0u8; table_size as usize];
        file.seek(SeekFrom::Start(table_at))?;
        file.read_exact(&mut table)?;

        let (mut offsets, mut keys, mut at) = (vec![0u32], Vec::new(), 0u64);
        for (i, &entry) in table.as_chunks::<4>().0.iter().enumerate() {
            let entry = u32::from_le_bytes(entry);
            if entry & KEY != 0 {
                keys.push(i as u32);
            }
            at += u64::from(entry & !KEY);
            offsets.push(u32::try_from(at).map_err(|_| invalid())?);
        }
        if at != table_at || keys.first() != Some(&0) {
            return Err(invalid());
        }
        Ok(Self {
            file,
            format,
            offsets,
            keys,
        })
    }

    pub fn count(&self) -> u32 {
        self.offsets.len() as u32 - 1
    }

    pub fn largest(&self) -> u32 {
        self.offsets
            .windows(2)
            .map(|w| w[1] - w[0])
            .max()
            .unwrap_or(0)
    }

    pub fn size(&self, index: u32) -> usize {
        let i = index as usize;
        (self.offsets[i + 1] - self.offsets[i]) as usize
    }

    /// Reads frame `index` into the start of `buffer`.
    pub fn read(&self, index: u32, buffer: &mut [u8]) -> io::Result<()> {
        let mut at = u64::from(self.offsets[index as usize]);
        let mut rest = &mut buffer[..self.size(index)];
        while !rest.is_empty() {
            let n = self.file.seek_read(rest, at)?;
            if n == 0 {
                return Err(invalid());
            }
            at += n as u64;
            rest = &mut rest[n..];
        }
        Ok(())
    }

    /// The last key frame up to and including `index`.
    pub fn key_before(&self, index: u32) -> u32 {
        self.keys[self.keys.partition_point(|&k| k <= index).max(1) - 1]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMAT: Format = Format {
        width: 1920,
        height: 1080,
        millifps: 23976,
    };

    fn temp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("frame-lite-{}-{name}", std::process::id()))
    }

    #[test]
    fn frames_come_back_unchanged() {
        let path = temp("roundtrip");
        let mut w = Writer::new(&path).unwrap();
        for (data, key) in [
            (&b"key0"[..], true),
            (b"p1", false),
            (b"p-two", false),
            (b"K3", true),
        ] {
            w.push(data, key).unwrap();
        }
        w.finish(FORMAT).unwrap();

        let f = Frames::open(&path).unwrap();
        assert_eq!((f.count(), f.largest(), f.format), (4, 5, FORMAT));
        let mut buffer = [0u8; 8];
        f.read(2, &mut buffer).unwrap();
        assert_eq!(&buffer[..f.size(2)], b"p-two");
        assert_eq!([0, 1, 2, 3].map(|i| f.key_before(i)), [0, 0, 0, 3]);
        drop(f);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn broken_files_are_rejected() {
        let path = temp("broken");
        let mut w = Writer::new(&path).unwrap();
        w.push(b"abcdef", true).unwrap();
        w.finish(FORMAT).unwrap();
        let good = std::fs::read(&path).unwrap();
        for bad in [&good[1..], &good[..good.len() - 1], &good[..10], &[]] {
            std::fs::write(&path, bad).unwrap();
            assert!(Frames::open(&path).is_err());
        }
        let mut w = Writer::new(&path).unwrap();
        w.push(b"p", false).unwrap();
        assert!(w.finish(FORMAT).is_err());
        std::fs::remove_file(path).unwrap();
    }
}
