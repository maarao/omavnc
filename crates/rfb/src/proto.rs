//! Wire helpers: big-endian reads, client message builders, error plumbing.

use std::io::{self, Read};
use std::sync::{Mutex, MutexGuard};

use crate::Error;

/// A protocol violation carried inside an `io::Error`, so decoders can use
/// `?` on reads and still surface as [`Error::Protocol`].
#[derive(Debug)]
pub(crate) struct Violation(pub String);

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Violation {}

pub(crate) fn violation(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, Violation(msg.into()))
}

/// Turn an I/O error into the public error, unwrapping protocol violations.
pub(crate) fn classify(e: io::Error) -> Error {
    let msg = e
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<Violation>())
        .map(|v| v.0.clone());
    match msg {
        Some(msg) => Error::Protocol(msg),
        None => Error::Io(e),
    }
}

pub(crate) trait Ctx<T> {
    fn ctx(self) -> Result<T, Error>;
}

impl<T> Ctx<T> for io::Result<T> {
    fn ctx(self) -> Result<T, Error> {
        self.map_err(classify)
    }
}

/// Lock, ignoring poisoning: the data is plain state that stays usable.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) trait ReadExt: Read {
    fn read_u8(&mut self) -> io::Result<u8> {
        Ok(self.read_fixed::<1>()?[0])
    }

    fn read_u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_be_bytes(self.read_fixed()?))
    }

    fn read_u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.read_fixed()?))
    }

    fn read_i32(&mut self) -> io::Result<i32> {
        Ok(i32::from_be_bytes(self.read_fixed()?))
    }

    fn read_fixed<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut b = [0u8; N];
        self.read_exact(&mut b)?;
        Ok(b)
    }

    /// Read exactly `n` bytes, growing the buffer as data arrives so a bogus
    /// length can't make us allocate gigabytes up front.
    fn read_vec(&mut self, n: usize) -> io::Result<Vec<u8>>
    where
        Self: Sized,
    {
        let mut v = Vec::with_capacity(n.min(1 << 20));
        self.take(n as u64).read_to_end(&mut v)?;
        if v.len() != n {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(v)
    }

    fn skip(&mut self, n: u64) -> io::Result<()>
    where
        Self: Sized,
    {
        let copied = io::copy(&mut self.take(n), &mut io::sink())?;
        if copied != n {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }

    /// A u32 length followed by that many bytes, decoded as (lossy) UTF-8.
    fn read_string(&mut self) -> io::Result<String>
    where
        Self: Sized,
    {
        let len = self.read_u32()? as usize;
        Ok(String::from_utf8_lossy(&self.read_vec(len)?).into_owned())
    }
}

impl<R: Read> ReadExt for R {}

pub(crate) fn latin1_decode(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

pub(crate) fn latin1_encode(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| if (c as u32) < 0x100 { c as u8 } else { b'?' })
        .collect()
}

// Encodings.
pub(crate) const ENC_RAW: i32 = 0;
pub(crate) const ENC_COPYRECT: i32 = 1;
pub(crate) const ENC_TIGHT: i32 = 7;
pub(crate) const ENC_ZRLE: i32 = 16;
pub(crate) const ENC_CURSOR: i32 = -239;
pub(crate) const ENC_DESKTOP_SIZE: i32 = -223;
pub(crate) const ENC_EXT_DESKTOP_SIZE: i32 = -308;
pub(crate) const ENC_LAST_RECT: i32 = -224;
const ENC_COMPRESS_LEVEL_6: i32 = -256 + 6;
const ENC_QUALITY_LEVEL_8: i32 = -32 + 8;

pub(crate) const ENCODINGS: [i32; 11] = [
    ENC_TIGHT,
    ENC_ZRLE,
    ENC_COPYRECT,
    ENC_RAW,
    ENC_CURSOR,
    ENC_DESKTOP_SIZE,
    ENC_EXT_DESKTOP_SIZE,
    ENC_LAST_RECT,
    ENC_COMPRESS_LEVEL_6,
    ENC_QUALITY_LEVEL_8,
    0xc0a1e5ceu32 as i32, // Extended Clipboard
];

/// SetPixelFormat: 32 bpp, depth 24, little-endian true colour, R<<16 G<<8 B.
pub(crate) fn set_pixel_format() -> Vec<u8> {
    let mut m = vec![0u8, 0, 0, 0];
    m.extend_from_slice(&[32, 24, 0, 1]);
    for _ in 0..3 {
        m.extend_from_slice(&255u16.to_be_bytes());
    }
    m.extend_from_slice(&[16, 8, 0, 0, 0, 0]);
    m
}

pub(crate) fn set_encodings() -> Vec<u8> {
    let mut m = vec![2u8, 0];
    m.extend_from_slice(&(ENCODINGS.len() as u16).to_be_bytes());
    for e in ENCODINGS {
        m.extend_from_slice(&e.to_be_bytes());
    }
    m
}

pub(crate) fn update_request(incremental: bool, width: u16, height: u16) -> Vec<u8> {
    let mut m = vec![3u8, incremental as u8, 0, 0, 0, 0];
    m.extend_from_slice(&width.to_be_bytes());
    m.extend_from_slice(&height.to_be_bytes());
    m
}

pub(crate) fn key_event(keysym: u32, down: bool) -> Vec<u8> {
    let mut m = vec![4u8, down as u8, 0, 0];
    m.extend_from_slice(&keysym.to_be_bytes());
    m
}

pub(crate) fn pointer_event(x: u16, y: u16, mask: u8) -> Vec<u8> {
    let mut m = vec![5u8, mask];
    m.extend_from_slice(&x.to_be_bytes());
    m.extend_from_slice(&y.to_be_bytes());
    m
}

pub(crate) fn client_cut_text(text: &str) -> Vec<u8> {
    let bytes = latin1_encode(text);
    let mut m = vec![6u8, 0, 0, 0];
    m.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    m.extend_from_slice(&bytes);
    m
}

/// One screen of an ExtendedDesktopSize layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Screen {
    pub id: u32,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub flags: u32,
}

pub(crate) fn set_desktop_size(width: u16, height: u16, screens: &[Screen]) -> Vec<u8> {
    let mut m = vec![251u8, 0];
    m.extend_from_slice(&width.to_be_bytes());
    m.extend_from_slice(&height.to_be_bytes());
    m.extend_from_slice(&[screens.len() as u8, 0]);
    for s in screens {
        m.extend_from_slice(&s.id.to_be_bytes());
        m.extend_from_slice(&s.x.to_be_bytes());
        m.extend_from_slice(&s.y.to_be_bytes());
        m.extend_from_slice(&s.w.to_be_bytes());
        m.extend_from_slice(&s.h.to_be_bytes());
        m.extend_from_slice(&s.flags.to_be_bytes());
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_format_layout() {
        let m = set_pixel_format();
        assert_eq!(m.len(), 20);
        assert_eq!(
            &m[4..],
            &[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]
        );
    }

    #[test]
    fn encodings_order() {
        let m = set_encodings();
        assert_eq!(m.len(), 4 + 4 * ENCODINGS.len());
        let first = i32::from_be_bytes(m[4..8].try_into().unwrap());
        assert_eq!(first, 7);
        assert!(ENCODINGS.contains(&-250) && ENCODINGS.contains(&-24));
    }

    #[test]
    fn latin1() {
        assert_eq!(latin1_encode("aé€"), vec![b'a', 0xe9, b'?']);
        assert_eq!(latin1_decode(&[b'a', 0xe9]), "aé");
    }

    #[test]
    fn violation_classifies_as_protocol() {
        assert!(matches!(classify(violation("x")), Error::Protocol(m) if m == "x"));
        assert!(matches!(
            classify(io::ErrorKind::UnexpectedEof.into()),
            Error::Io(_)
        ));
    }
}
