//! RFB Extended Clipboard. Only plain text is shared. Until the server
//! advertises capabilities, positive lengths still mean ISO-8859-1.
use std::io::{self, Read, Write};

use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};

use crate::proto::{self, ReadExt, violation};

const TEXT: u32 = 1;
const CAPS: u32 = 1 << 24;
const REQUEST: u32 = 1 << 25;
const PEEK: u32 = 1 << 26;
const NOTIFY: u32 = 1 << 27;
const PROVIDE: u32 = 1 << 28;
const ACTIONS: u32 = 0xff00_0000;
const MAX_TEXT: usize = 16 << 20;
const MAX_MESSAGE: usize = MAX_TEXT + (1 << 20);

#[derive(Default)]
pub(crate) struct Clipboard {
    peer: u32,
    unsolicited: usize,
    // Only serve requests for text we have already chosen to share.
    local: Option<String>,
}

fn packet(flags: u32, data: &[u8]) -> Vec<u8> {
    let mut m = vec![6, 0, 0, 0];
    m.extend_from_slice(&(-((4 + data.len()) as i32)).to_be_bytes());
    m.extend_from_slice(&flags.to_be_bytes());
    m.extend_from_slice(data);
    m
}

fn provide(text: &str) -> Vec<u8> {
    let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
    // All writes are to an in-memory Vec.
    z.write_all(&((text.len() + 1) as u32).to_be_bytes())
        .unwrap();
    z.write_all(text.as_bytes()).unwrap();
    z.write_all(&[0]).unwrap();
    packet(PROVIDE | TEXT, &z.finish().unwrap())
}

fn decode(data: &[u8]) -> io::Result<String> {
    let mut z = ZlibDecoder::new(data);
    let size = z.read_u32()? as usize;
    if size > MAX_TEXT {
        return Err(violation("clipboard text too large"));
    }
    let mut bytes = z.read_vec(size)?;
    if bytes.last() == Some(&0) {
        bytes.pop();
    }
    Ok(String::from_utf8_lossy(&bytes).replace("\r\n", "\n"))
}

impl Clipboard {
    pub fn send(&mut self, text: &str) -> Vec<u8> {
        self.local = None;
        if text.len() >= MAX_TEXT {
            return Vec::new();
        }
        let wire = text.replace("\r\n", "\n").replace('\n', "\r\n");
        if wire.len() >= MAX_TEXT {
            return Vec::new();
        }
        self.local = Some(wire);
        self.announce()
    }

    fn announce(&self) -> Vec<u8> {
        let Some(text) = self.local.as_deref() else {
            return Vec::new();
        };
        if self.peer & (TEXT | PROVIDE) == TEXT | PROVIDE {
            if text.len() < self.unsolicited {
                return provide(text);
            }
            if self.peer & NOTIFY != 0 {
                return packet(NOTIFY | TEXT, &[]);
            }
        }
        proto::client_cut_text(&text.replace("\r\n", "\n"))
    }

    pub fn receive(
        &mut self,
        extended: bool,
        mut data: &[u8],
        send: impl Fn(Vec<u8>),
    ) -> io::Result<Option<String>> {
        if !extended {
            self.local = None;
            return Ok(Some(proto::latin1_decode(data)));
        }
        let flags = data.read_u32()?;
        let text = flags & TEXT != 0;
        if flags & CAPS != 0 {
            let first = self.peer == 0;
            self.peer = flags;
            self.unsolicited = if text { data.read_u32()? as usize } else { 0 };
            send(packet(
                CAPS | REQUEST | PEEK | NOTIFY | PROVIDE | TEXT,
                &0u32.to_be_bytes(),
            ));
            // A slow server can negotiate after the initial local sync.
            if first && self.local.is_some() && text && flags & PROVIDE != 0 {
                send(self.announce());
            }
        } else {
            match flags & ACTIONS {
                PEEK if self.peer & NOTIFY != 0 => {
                    send(packet(NOTIFY | u32::from(self.local.is_some()), &[]))
                }
                REQUEST if text => {
                    if let Some(s) = &self.local {
                        send(provide(s));
                    }
                }
                NOTIFY => {
                    self.local = None;
                    if text && self.peer & REQUEST != 0 {
                        send(packet(REQUEST | TEXT, &[]));
                    }
                }
                PROVIDE if text => {
                    self.local = None;
                    return decode(data).map(Some);
                }
                _ => {}
            }
        }
        Ok(None)
    }
}

/// Read the entire bounded packet before taking the clipboard lock. A slow
/// network must never block the UI thread trying to send a clipboard update.
pub(crate) fn read<R: Read>(r: &mut R, enabled: bool) -> io::Result<(bool, Vec<u8>)> {
    let len = r.read_i32()?;
    let size = len.unsigned_abs() as usize;
    if !enabled || size > MAX_MESSAGE {
        r.skip(size as u64)?;
        return Ok((true, Vec::new()));
    }
    Ok((len < 0, r.read_vec(size)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_shared_data_is_available_on_request() {
        let mut c = Clipboard::default();
        let request = (REQUEST | TEXT).to_be_bytes();
        c.receive(true, &request, |_| panic!("nothing shared"))
            .unwrap();
        assert_eq!(c.send("é"), proto::client_cut_text("é"));
        c.receive(false, b"remote", |_| unreachable!()).unwrap();
        c.receive(true, &request, |_| panic!("stale clipboard"))
            .unwrap();
    }

    #[test]
    fn oversized_inflated_text_is_rejected() {
        let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
        z.write_all(&u32::MAX.to_be_bytes()).unwrap();
        assert!(decode(&z.finish().unwrap()).is_err());
    }

    #[test]
    fn unsolicited_utf8_is_terminated_and_normalized() {
        let mut c = Clipboard {
            peer: TEXT | PROVIDE,
            unsolicited: 1024,
            ..Default::default()
        };
        let msg = c.send("A\n🐧");
        let mut raw = Vec::new();
        ZlibDecoder::new(&msg[12..]).read_to_end(&mut raw).unwrap();
        assert_eq!(&raw[4..], "A\r\n🐧\0".as_bytes());
        assert_eq!(decode(&msg[12..]).unwrap(), "A\n🐧");
    }
}
