//! The connection thread, the writer thread, and state shared with [`Session`].

use std::io::{self, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::clipboard::{self, Clipboard};
use crate::decode::{self, Decoders, Rect};
use crate::proto::{self, Ctx, ReadExt, Screen, lock};
use crate::{Config, Error, Event, Framebuffer};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A server that stalls mid-handshake shouldn't hang us forever.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct Shared {
    clipboard: Option<Mutex<Clipboard>>,
    pub authenticated: AtomicBool,
    bytes: AtomicU64,
    encoding: AtomicI32,
    pub fb: Arc<Mutex<Framebuffer>>,
    /// Outgoing messages for the writer thread. An empty message stops it.
    tx: mpsc::Sender<Vec<u8>>,
    /// The handshake is done and the session hasn't ended.
    live: AtomicBool,
    /// `close()` was called.
    closed: AtomicBool,
    pub can_resize: AtomicBool,
    /// The screen layout from the last ExtendedDesktopSize.
    screens: Mutex<Vec<Screen>>,
    stream: Mutex<Option<TcpStream>>,
    /// The first write failure, reported in preference to the read error it causes.
    write_error: Arc<Mutex<Option<io::Error>>>,
}

struct Metered<'a> {
    stream: TcpStream,
    bytes: &'a AtomicU64,
}

impl Read for Metered<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.stream.read(buf)?;
        self.bytes.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

#[cfg(target_os = "linux")]
fn tcp_rtt(stream: &TcpStream) -> Option<Duration> {
    use std::os::fd::AsRawFd;
    let mut info = std::mem::MaybeUninit::<libc::tcp_info>::zeroed();
    let mut len = size_of::<libc::tcp_info>() as libc::socklen_t;
    // SAFETY: the socket is borrowed for the call, and the supplied buffer
    // covers len bytes. tcp_info contains only integer fields.
    unsafe {
        if libc::getsockopt(
            stream.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_INFO,
            info.as_mut_ptr().cast(),
            &mut len,
        ) != 0
        {
            return None;
        }
        let micros = info.assume_init().tcpi_rtt;
        (micros != 0).then(|| Duration::from_micros(u64::from(micros)))
    }
}

impl Shared {
    pub fn statistics(&self) -> crate::Statistics {
        crate::Statistics {
            #[cfg(target_os = "linux")]
            rtt: lock(&self.stream).as_ref().and_then(tcp_rtt),
            #[cfg(not(target_os = "linux"))]
            rtt: None,
            received: self.bytes.load(Ordering::Relaxed),
            encoding: match self.encoding.load(Ordering::Relaxed) {
                proto::ENC_RAW => Some("Raw"),
                proto::ENC_TIGHT => Some("Tight"),
                proto::ENC_ZRLE => Some("ZRLE"),
                proto::ENC_COPYRECT => Some("CopyRect"),
                _ => None,
            },
        }
    }

    pub fn clipboard(&self, text: &str) {
        if let Some(clipboard) = &self.clipboard {
            let mut c = lock(clipboard);
            self.send(c.send(text));
        }
    }

    /// Queue a client message; dropped unless the session is live.
    pub fn send(&self, msg: Vec<u8>) {
        if self.live.load(Ordering::SeqCst) && !msg.is_empty() {
            let _ = self.tx.send(msg);
        }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.live.store(false, Ordering::SeqCst);
        if let Some(s) = lock(&self.stream).as_ref() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    pub fn request_resize(&self, width: u32, height: u32) {
        if !self.can_resize.load(Ordering::SeqCst) {
            return;
        }
        let (w, h) = (
            width.clamp(1, u16::MAX as u32) as u16,
            height.clamp(1, u16::MAX as u32) as u16,
        );
        let screen = match lock(&self.screens).first() {
            Some(s) => Screen {
                x: 0,
                y: 0,
                w,
                h,
                ..*s
            },
            None => Screen {
                id: 0,
                x: 0,
                y: 0,
                w,
                h,
                flags: 0,
            },
        };
        self.send(proto::set_desktop_size(w, h, &[screen]));
    }
}

pub(crate) fn start(config: Config) -> (Arc<Shared>, async_channel::Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    let shared = Arc::new(Shared {
        clipboard: (!config.disable_clipboard).then(Default::default),
        authenticated: AtomicBool::new(false),
        bytes: AtomicU64::new(0),
        encoding: AtomicI32::new(-1),
        fb: Arc::new(Mutex::new(Framebuffer::default())),
        tx,
        live: AtomicBool::new(false),
        closed: AtomicBool::new(false),
        can_resize: AtomicBool::new(false),
        screens: Mutex::new(Vec::new()),
        stream: Mutex::new(None),
        write_error: Arc::new(Mutex::new(None)),
    });
    let (events_tx, events_rx) = async_channel::unbounded();
    let thread_shared = shared.clone();
    std::thread::Builder::new()
        .name("rfb-session".into())
        .spawn(move || {
            let mut events = Events {
                tx: events_tx,
                sent: 0,
                last_frame: None,
            };
            let result = run(&thread_shared, &config, rx, &mut events);
            thread_shared.live.store(false, Ordering::SeqCst);
            let _ = thread_shared.tx.send(Vec::new());
            if let Some(s) = lock(&thread_shared.stream).take() {
                let _ = s.shutdown(Shutdown::Both);
            }
            let err = match result {
                _ if thread_shared.closed.load(Ordering::SeqCst) => None,
                Ok(()) => None,
                Err(Error::Io(e)) => Some(Error::Io(
                    lock(&thread_shared.write_error).take().unwrap_or(e),
                )),
                Err(e) => Some(e),
            };
            events.send(Event::Disconnected(err));
        })
        .expect("spawn session thread");
    (shared, events_rx)
}

/// Event sender that coalesces `FrameUpdated`: a new one is only queued once
/// the viewer has taken the previous one off the channel.
struct Events {
    tx: async_channel::Sender<Event>,
    /// Events ever queued.
    sent: u64,
    /// Sequence number of the last queued `FrameUpdated`.
    last_frame: Option<u64>,
}

impl Events {
    /// Queue an event; false if the receiver is gone.
    fn send(&mut self, event: Event) -> bool {
        let ok = self.tx.send_blocking(event).is_ok();
        self.sent += 1;
        ok
    }

    fn frame_updated(&mut self) -> bool {
        let consumed = self.sent - self.tx.len() as u64;
        if self.last_frame.is_some_and(|seq| seq >= consumed) {
            return !self.tx.is_closed();
        }
        self.last_frame = Some(self.sent);
        self.send(Event::FrameUpdated)
    }
}

fn open(config: &Config) -> Result<TcpStream, Error> {
    let addrs = (config.host.as_str(), config.port)
        .to_socket_addrs()
        .map_err(Error::Connect)?;
    let mut last = io::Error::new(
        io::ErrorKind::NotFound,
        format!("{} resolved to no addresses", config.host),
    );
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(Error::Connect(last))
}

fn closed_err() -> Error {
    Error::Io(io::Error::new(io::ErrorKind::ConnectionAborted, "closed"))
}

fn run(
    shared: &Shared,
    config: &Config,
    out_rx: mpsc::Receiver<Vec<u8>>,
    events: &mut Events,
) -> Result<(), Error> {
    if shared.closed.load(Ordering::SeqCst) {
        return Err(closed_err());
    }
    let stream = open(config)?;
    let _ = stream.set_nodelay(true);
    // Detect a silent network loss even on a completely static desktop.
    let socket = socket2::SockRef::from(&stream);
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(15))
        .with_interval(Duration::from_secs(5))
        .with_retries(3);
    let _ = socket.set_tcp_keepalive(&keepalive);
    #[cfg(target_os = "linux")]
    let _ = socket.set_tcp_user_timeout(Some(Duration::from_secs(30)));
    *lock(&shared.stream) = Some(stream.try_clone().map_err(Error::Io)?);
    if shared.closed.load(Ordering::SeqCst) {
        return Err(closed_err());
    }

    stream
        .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
        .map_err(Error::Io)?;
    let mut writer = stream.try_clone().map_err(Error::Io)?;
    let mut reader = BufReader::with_capacity(
        1 << 16,
        Metered {
            stream,
            bytes: &shared.bytes,
        },
    );
    let init = crate::handshake::handshake(&mut reader, &mut writer, config)?;
    shared
        .authenticated
        .store(init.authenticated, Ordering::Release);
    reader
        .get_ref()
        .stream
        .set_read_timeout(None)
        .map_err(Error::Io)?;

    let (width, height) = (init.width, init.height);
    {
        let mut fb = lock(&shared.fb);
        resize(&mut fb, width, height);
    }

    // Initial messages go out before anything the viewer queues.
    writer
        .write_all(&proto::set_pixel_format())
        .map_err(Error::Io)?;
    writer
        .write_all(&proto::set_encodings())
        .map_err(Error::Io)?;
    writer
        .write_all(&proto::update_request(false, width, height))
        .map_err(Error::Io)?;

    let error_slot = shared.write_error.clone();
    std::thread::Builder::new()
        .name("rfb-writer".into())
        .spawn(move || write_loop(writer, out_rx, error_slot))
        .map_err(Error::Io)?;

    shared.live.store(true, Ordering::SeqCst);
    if shared.closed.load(Ordering::SeqCst) {
        shared.live.store(false, Ordering::SeqCst);
        return Err(closed_err());
    }
    if !events.send(Event::Connected {
        name: init.name,
        width: width as u32,
        height: height as u32,
    }) {
        return Ok(());
    }

    message_loop(shared, &mut reader, events)
}

fn write_loop(
    mut stream: TcpStream,
    rx: mpsc::Receiver<Vec<u8>>,
    error: Arc<Mutex<Option<io::Error>>>,
) {
    while let Ok(msg) = rx.recv() {
        if msg.is_empty() {
            break;
        }
        if let Err(e) = stream.write_all(&msg) {
            *lock(&error) = Some(e);
            let _ = stream.shutdown(Shutdown::Both);
            break;
        }
    }
}

fn resize(fb: &mut Framebuffer, width: u16, height: u16) {
    fb.width = width as u32;
    fb.height = height as u32;
    fb.pixels.clear();
    fb.pixels
        .resize(width as usize * height as usize, 0xFF00_0000);
    fb.generation += 1;
}

fn message_loop<R: Read>(shared: &Shared, r: &mut R, events: &mut Events) -> Result<(), Error> {
    let mut decoders = Decoders::default();
    loop {
        let alive = match r.read_u8().ctx()? {
            0 => framebuffer_update(shared, r, events, &mut decoders)?,
            1 => {
                // SetColourMapEntries: we use true colour, so skip it.
                let _pad = r.read_u8().ctx()?;
                let _first = r.read_u16().ctx()?;
                let n = r.read_u16().ctx()?;
                r.skip(n as u64 * 6).ctx()?;
                true
            }
            2 => events.send(Event::Bell),
            3 => {
                let _pad: [u8; 3] = r.read_fixed().ctx()?;
                let (extended, data) = clipboard::read(r, shared.clipboard.is_some()).ctx()?;
                let Some(clipboard) = &shared.clipboard else {
                    continue;
                };
                let result = lock(clipboard).receive(extended, &data, |msg| shared.send(msg));
                // Malformed clipboard data has already been consumed. It
                // should not end an otherwise healthy desktop session.
                match result {
                    Ok(Some(text)) => events.send(Event::Clipboard(text)),
                    _ => true,
                }
            }
            t => return Err(Error::Protocol(format!("unknown server message type {t}"))),
        };
        if !alive {
            // Nobody is listening any more.
            return Ok(());
        }
    }
}

fn framebuffer_update<R: Read>(
    shared: &Shared,
    r: &mut R,
    events: &mut Events,
    dec: &mut Decoders,
) -> Result<bool, Error> {
    let _pad = r.read_u8().ctx()?;
    let count = r.read_u16().ctx()?;
    let mut resized = false;
    for _ in 0..count {
        let x = r.read_u16().ctx()?;
        let y = r.read_u16().ctx()?;
        let w = r.read_u16().ctx()?;
        let h = r.read_u16().ctx()?;
        let encoding = r.read_i32().ctx()?;
        if matches!(
            encoding,
            proto::ENC_RAW | proto::ENC_TIGHT | proto::ENC_ZRLE | proto::ENC_COPYRECT
        ) {
            shared.encoding.store(encoding, Ordering::Relaxed);
        }
        match encoding {
            proto::ENC_RAW => {
                let px = decode::decode_raw(r, w, h).ctx()?;
                decode::blit(&mut lock(&shared.fb), x, y, w, h, &Rect::Pixels(px));
            }
            proto::ENC_COPYRECT => {
                let (sx, sy) = decode::read_copyrect(r).ctx()?;
                decode::copy_rect(&mut lock(&shared.fb), sx, sy, x, y, w, h);
            }
            proto::ENC_ZRLE => {
                let px = dec.zrle(r, w, h).ctx()?;
                decode::blit(&mut lock(&shared.fb), x, y, w, h, &Rect::Pixels(px));
            }
            proto::ENC_TIGHT => {
                let rect = dec.tight(r, w, h).ctx()?;
                decode::blit(&mut lock(&shared.fb), x, y, w, h, &rect);
            }
            proto::ENC_CURSOR => {
                let cursor = decode::decode_cursor(r, x, y, w, h).ctx()?;
                if !events.send(Event::CursorChanged(cursor)) {
                    return Ok(false);
                }
            }
            proto::ENC_DESKTOP_SIZE => {
                resized |= apply_size(shared, events, w, h);
            }
            proto::ENC_EXT_DESKTOP_SIZE => {
                let n = r.read_u8().ctx()?;
                let _pad: [u8; 3] = r.read_fixed().ctx()?;
                let mut screens = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    screens.push(Screen {
                        id: r.read_u32().ctx()?,
                        x: r.read_u16().ctx()?,
                        y: r.read_u16().ctx()?,
                        w: r.read_u16().ctx()?,
                        h: r.read_u16().ctx()?,
                        flags: r.read_u32().ctx()?,
                    });
                }
                shared.can_resize.store(true, Ordering::SeqCst);
                // y is the status of a resize we asked for; nonzero = refused,
                // and the size is unchanged.
                if y == 0 {
                    *lock(&shared.screens) = screens;
                    resized |= apply_size(shared, events, w, h);
                }
            }
            proto::ENC_LAST_RECT => break,
            e => {
                return Err(Error::Protocol(format!(
                    "server used unrequested encoding {e}"
                )));
            }
        }
    }

    let (width, height) = {
        let mut fb = lock(&shared.fb);
        fb.generation += 1;
        (fb.width as u16, fb.height as u16)
    };
    if !events.frame_updated() {
        return Ok(false);
    }
    shared.send(proto::update_request(!resized, width, height));
    Ok(true)
}

/// Resize the framebuffer if the size changed; true if it did.
fn apply_size(shared: &Shared, events: &mut Events, w: u16, h: u16) -> bool {
    {
        let mut fb = lock(&shared.fb);
        if fb.width == w as u32 && fb.height == h as u32 {
            return false;
        }
        resize(&mut fb, w, h);
    }
    events.send(Event::Resized {
        width: w as u32,
        height: h as u32,
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_updates_coalesce() {
        let (tx, rx) = async_channel::unbounded();
        let mut ev = Events {
            tx,
            sent: 0,
            last_frame: None,
        };
        assert!(ev.frame_updated());
        assert!(ev.frame_updated());
        assert!(ev.send(Event::Bell));
        assert!(ev.frame_updated());
        assert_eq!(rx.len(), 2, "second and third FrameUpdated coalesced");
        assert!(matches!(rx.try_recv(), Ok(Event::FrameUpdated)));
        // The pending one is consumed; Bell is still queued.
        assert!(ev.frame_updated());
        assert!(ev.frame_updated());
        assert!(matches!(rx.try_recv(), Ok(Event::Bell)));
        assert!(matches!(rx.try_recv(), Ok(Event::FrameUpdated)));
        assert!(rx.try_recv().is_err());
    }
}
