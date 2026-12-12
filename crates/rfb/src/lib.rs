//! A VNC (RFB 3.3–3.8) client.
//!
//! [`connect`] starts a session on its own thread and hands back a [`Session`]
//! for sending input and an event receiver. The receiver is an
//! `async_channel::Receiver`, so a GUI can await it on its own executor
//! without a runtime, and a test can block on it with `recv_blocking`.
//!
//! The decoded screen lives in a shared [`Framebuffer`]: the session writes
//! into it and sends [`Event::FrameUpdated`] after each server update, and the
//! viewer reads it when it next draws. Updates are coalesced: if the viewer is
//! slow, it sees one event covering several updates rather than a backlog.
//!
//! THIS FILE IS THE CONTRACT the viewer app is written against. Keep every
//! public name and signature below; add private modules for the
//! implementation.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

mod clipboard;
mod decode;
mod handshake;
mod proto;
mod session;

/// Where to connect and with which credentials.
#[derive(Clone, Debug, Default)]
pub struct Config {
    pub host: String,
    pub port: u16,
    /// Needed by the username-and-password security types (Apple DH, type 30).
    pub username: Option<String>,
    pub password: Option<String>,
    /// Ask the server to leave other viewers connected.
    pub shared: bool,
    /// Ignore incoming clipboard updates and never send clipboard data.
    pub disable_clipboard: bool,
}

/// What the server asked for that the config didn't have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialKind {
    Password,
    UsernameAndPassword,
}

#[derive(Debug)]
pub enum Error {
    /// Couldn't reach the server (DNS, refused, timeout).
    Connect(std::io::Error),
    /// The connection dropped or broke mid-session.
    Io(std::io::Error),
    /// The server needs credentials the config didn't include. Prompt and
    /// connect again.
    CredentialsRequired(CredentialKind),
    /// The server rejected the credentials, with its reason if it gave one.
    AuthFailed(String),
    /// None of the server's security types are ones this client supports;
    /// carries the server's list.
    UnsupportedSecurity(Vec<u8>),
    /// The server sent something that breaks the protocol.
    Protocol(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Connect(e) => write!(f, "couldn't connect: {e}"),
            Error::Io(e) => write!(f, "connection lost: {e}"),
            Error::CredentialsRequired(CredentialKind::Password) => {
                write!(f, "the server needs a password")
            }
            Error::CredentialsRequired(CredentialKind::UsernameAndPassword) => {
                write!(f, "the server needs a username and password")
            }
            Error::AuthFailed(reason) if reason.is_empty() => write!(f, "authentication failed"),
            Error::AuthFailed(reason) => write!(f, "authentication failed: {reason}"),
            Error::UnsupportedSecurity(types) => {
                write!(f, "no supported security type (server offers {types:?})")
            }
            Error::Protocol(msg) => write!(f, "protocol error: {msg}"),
        }
    }
}

impl std::error::Error for Error {}

/// The remote screen, 32-bit pixels as `0xAARRGGBB` in native endianness
/// (so a little-endian byte view is BGRA), alpha always 0xFF.
#[derive(Clone, Debug, Default)]
pub struct Framebuffer {
    pub width: u32,
    pub height: u32,
    /// `width * height` pixels, row-major.
    pub pixels: Vec<u32>,
    /// Bumped on every change, so a viewer can tell whether it is stale.
    pub generation: u64,
}

/// The remote cursor's image, from the Cursor pseudo-encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub width: u32,
    pub height: u32,
    pub hotspot_x: u32,
    pub hotspot_y: u32,
    /// `width * height * 4` bytes, straight (non-premultiplied) RGBA. A
    /// zero-size cursor means the server wants the pointer hidden.
    pub rgba: Vec<u8>,
}

#[derive(Debug)]
pub enum Event {
    /// The handshake finished; the framebuffer has been sized.
    Connected {
        name: String,
        width: u32,
        height: u32,
    },
    /// The server changed the desktop size (DesktopSize / ExtendedDesktopSize).
    Resized {
        width: u32,
        height: u32,
    },
    /// The framebuffer has new content.
    FrameUpdated,
    /// The server sent a new cursor shape.
    CursorChanged(Cursor),
    /// The server's clipboard changed.
    Clipboard(String),
    Bell,
    /// The session is over. `None` means it was closed from this side.
    Disconnected(Option<Error>),
}

/// Pointer button mask bits, as RFB defines them.
pub mod buttons {
    pub const LEFT: u8 = 1 << 0;
    pub const MIDDLE: u8 = 1 << 1;
    pub const RIGHT: u8 = 1 << 2;
    pub const WHEEL_UP: u8 = 1 << 3;
    pub const WHEEL_DOWN: u8 = 1 << 4;
    pub const WHEEL_LEFT: u8 = 1 << 5;
    pub const WHEEL_RIGHT: u8 = 1 << 6;
}

#[derive(Default, Clone, Copy, Debug)]
pub struct Statistics {
    pub rtt: Option<std::time::Duration>,
    pub received: u64,
    pub encoding: Option<&'static str>,
}

/// A handle to a running session. Cheap to clone; every method is
/// non-blocking and safe to call from the GUI thread. Calls after the session
/// has ended are ignored.
#[derive(Clone)]
pub struct Session {
    // Implementation-defined.
    shared: Arc<session::Shared>,
}

impl Session {
    /// The shared framebuffer. Lock it briefly: the session writes into it.
    pub fn framebuffer(&self) -> Arc<Mutex<Framebuffer>> {
        self.shared.fb.clone()
    }

    /// Pointer position in framebuffer pixels, with the full button mask.
    pub fn pointer(&self, x: u16, y: u16, button_mask: u8) {
        self.shared.send(proto::pointer_event(x, y, button_mask));
    }

    /// An X11 keysym going down or up.
    pub fn key(&self, keysym: u32, down: bool) {
        self.shared.send(proto::key_event(keysym, down));
    }

    /// Send the local clipboard to the server.
    pub fn clipboard(&self, text: &str) {
        self.shared.clipboard(text);
    }

    /// Ask the server to resize the remote desktop (ExtendedDesktopSize /
    /// SetDesktopSize). Ignored when the server doesn't support it.
    pub fn request_resize(&self, width: u32, height: u32) {
        self.shared.request_resize(width, height);
    }

    /// Whether the server supports [`Session::request_resize`]; known after
    /// the first framebuffer update.
    pub fn can_resize(&self) -> bool {
        self.shared.can_resize.load(Ordering::SeqCst)
    }

    /// Whether the completed handshake actually checked credentials.
    pub fn authenticated(&self) -> bool {
        self.shared.authenticated.load(Ordering::Acquire)
    }

    /// Current Linux TCP round-trip estimate, incoming bytes and latest encoding.
    pub fn statistics(&self) -> Statistics {
        self.shared.statistics()
    }

    /// End the session. The receiver then gets `Disconnected(None)`.
    pub fn close(&self) {
        self.shared.close();
    }
}

/// Start connecting on a background thread. Errors arrive as
/// `Event::Disconnected(Some(_))`; this never blocks.
pub fn connect(config: Config) -> (Session, async_channel::Receiver<Event>) {
    let (shared, events) = session::start(config);
    (Session { shared }, events)
}

/// X11 keysyms for keys that aren't printable characters, for mapping a GUI's
/// key names. Printable characters map to their keysym with [`char_keysym`].
pub mod keysym {
    pub const BACKSPACE: u32 = 0xff08;
    pub const TAB: u32 = 0xff09;
    pub const RETURN: u32 = 0xff0d;
    pub const ESCAPE: u32 = 0xff1b;
    pub const DELETE: u32 = 0xffff;
    pub const HOME: u32 = 0xff50;
    pub const LEFT: u32 = 0xff51;
    pub const UP: u32 = 0xff52;
    pub const RIGHT: u32 = 0xff53;
    pub const DOWN: u32 = 0xff54;
    pub const PAGE_UP: u32 = 0xff55;
    pub const PAGE_DOWN: u32 = 0xff56;
    pub const END: u32 = 0xff57;
    pub const INSERT: u32 = 0xff63;
    pub const MENU: u32 = 0xff67;
    pub const F1: u32 = 0xffbe; // F2..F24 follow consecutively
    pub const SHIFT_L: u32 = 0xffe1;
    pub const SHIFT_R: u32 = 0xffe2;
    pub const CONTROL_L: u32 = 0xffe3;
    pub const CONTROL_R: u32 = 0xffe4;
    pub const CAPS_LOCK: u32 = 0xffe5;
    pub const META_L: u32 = 0xffe7;
    pub const ALT_L: u32 = 0xffe9;
    pub const ALT_R: u32 = 0xffea;
    pub const SUPER_L: u32 = 0xffeb;
    pub const SUPER_R: u32 = 0xffec;
}

/// The keysym for a printable character: Latin-1 maps to itself, everything
/// else to `0x0100_0000 + codepoint`.
pub fn char_keysym(c: char) -> u32 {
    let cp = c as u32;
    if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) {
        cp
    } else {
        0x0100_0000 + cp
    }
}
