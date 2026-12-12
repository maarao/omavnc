//! The session behind a viewer: the real `rfb` client, or a generated demo
//! desktop (`--demo`) that goes through exactly the same drawing and input
//! path, for trying the viewer without a server.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use rfb::{Config, CredentialKind, Cursor, Error, Event, Framebuffer};

/// Which credentials the demo server wants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemoAuth {
    None,
    Password,
    UsernameAndPassword,
}

pub const DEMO_PASSWORD: &str = "demo";

#[derive(Clone)]
pub enum Remote {
    Rfb(rfb::Session, Arc<AtomicBool>),
    Demo(Arc<Demo>),
    /// The client failed before a session existed.
    Dead,
}

/// Runs an `rfb` call, turning a panic (an unfinished library) into `None`
/// and marking the session dead so it isn't called again.
fn guard<T>(dead: &AtomicBool, f: impl FnOnce() -> T) -> Option<T> {
    if dead.load(Ordering::Relaxed) {
        return None;
    }
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => Some(v),
        Err(_) => {
            dead.store(true, Ordering::Relaxed);
            None
        }
    }
}

pub fn connect(config: Config, demo: Option<DemoAuth>) -> (Remote, async_channel::Receiver<Event>) {
    if let Some(auth) = demo {
        let (demo, rx) = Demo::start(config, auth);
        return (Remote::Demo(demo), rx);
    }
    match catch_unwind(AssertUnwindSafe(|| rfb::connect(config))) {
        Ok((session, rx)) => (Remote::Rfb(session, Arc::new(AtomicBool::new(false))), rx),
        Err(_) => {
            let (tx, rx) = async_channel::unbounded();
            let _ = tx.send_blocking(Event::Disconnected(Some(Error::Protocol(
                "this build's VNC client isn't finished yet".into(),
            ))));
            (Remote::Dead, rx)
        }
    }
}

impl Remote {
    pub fn authenticated(&self) -> bool {
        matches!(self, Self::Rfb(session, _) if session.authenticated())
    }

    pub fn statistics(&self) -> rfb::Statistics {
        match self {
            Self::Rfb(session, _) => session.statistics(),
            _ => rfb::Statistics {
                encoding: Some("Demo"),
                ..Default::default()
            },
        }
    }

    pub fn framebuffer(&self) -> Option<Arc<Mutex<Framebuffer>>> {
        match self {
            Remote::Rfb(s, dead) => guard(dead, || s.framebuffer()),
            Remote::Demo(d) => Some(d.fb.clone()),
            Remote::Dead => None,
        }
    }

    pub fn pointer(&self, x: u16, y: u16, mask: u8) {
        match self {
            Remote::Rfb(s, dead) => {
                guard(dead, || s.pointer(x, y, mask));
            }
            Remote::Demo(d) => d.pointer(x, y, mask),
            Remote::Dead => {}
        }
    }

    pub fn key(&self, keysym: u32, down: bool) {
        match self {
            Remote::Rfb(s, dead) => {
                guard(dead, || s.key(keysym, down));
            }
            Remote::Demo(_) => log::info!(
                "demo: key {keysym:#06x} {}",
                if down { "down" } else { "up" }
            ),
            Remote::Dead => {}
        }
    }

    pub fn clipboard(&self, text: &str) {
        match self {
            Remote::Rfb(s, dead) => {
                guard(dead, || s.clipboard(text));
            }
            Remote::Demo(_) => {
                log::info!("demo: clipboard from local, {} chars", text.chars().count())
            }
            Remote::Dead => {}
        }
    }

    pub fn request_resize(&self, w: u32, h: u32) {
        match self {
            Remote::Rfb(s, dead) => {
                guard(dead, || s.request_resize(w, h));
            }
            Remote::Demo(d) => d.resize(w, h),
            Remote::Dead => {}
        }
    }

    pub fn can_resize(&self) -> bool {
        match self {
            Remote::Rfb(s, dead) => guard(dead, || s.can_resize()).unwrap_or(false),
            Remote::Demo(_) => true,
            Remote::Dead => false,
        }
    }

    pub fn close(&self) {
        match self {
            Remote::Rfb(s, dead) => {
                guard(dead, || s.close());
            }
            Remote::Demo(d) => d.closed.store(true, Ordering::Relaxed),
            Remote::Dead => {}
        }
    }
}

/// A fake server: a generated desktop with an animated tile, a pointer
/// trail drawn into the framebuffer (so mapping errors are visible) and a
/// cursor shape that changes with the area under it.
pub struct Demo {
    fb: Arc<Mutex<Framebuffer>>,
    state: Mutex<DemoState>,
    closed: AtomicBool,
    tx: async_channel::Sender<Event>,
}

#[derive(Default)]
struct DemoState {
    pointer: (u16, u16),
    mask: u8,
    resize: Option<(u32, u32)>,
    /// Which cursor shape was last sent (0 arrow, 1 beam).
    shape: Option<u8>,
}

impl Demo {
    fn start(config: Config, auth: DemoAuth) -> (Arc<Demo>, async_channel::Receiver<Event>) {
        let (tx, rx) = async_channel::unbounded();
        let demo = Arc::new(Demo {
            fb: Arc::new(Mutex::new(Framebuffer::default())),
            state: Mutex::new(DemoState::default()),
            closed: AtomicBool::new(false),
            tx,
        });
        let runner = demo.clone();
        std::thread::Builder::new()
            .name("demo-server".into())
            .spawn(move || runner.run(config, auth))
            .expect("spawn demo thread");
        (demo, rx)
    }

    fn send(&self, e: Event) -> bool {
        self.tx.send_blocking(e).is_ok()
    }

    fn run(self: Arc<Self>, config: Config, auth: DemoAuth) {
        std::thread::sleep(Duration::from_millis(400)); // a handshake's worth of "Connecting…"
        let need_user = auth == DemoAuth::UsernameAndPassword;
        if auth != DemoAuth::None {
            let kind = if need_user {
                CredentialKind::UsernameAndPassword
            } else {
                CredentialKind::Password
            };
            let missing = config.password.is_none()
                || (need_user && config.username.as_deref().unwrap_or("").is_empty());
            if missing {
                self.send(Event::Disconnected(Some(Error::CredentialsRequired(kind))));
                return;
            }
            if config.password.as_deref() != Some(DEMO_PASSWORD) {
                self.send(Event::Disconnected(Some(Error::AuthFailed(format!(
                    "wrong password (the demo's is \"{DEMO_PASSWORD}\")"
                )))));
                return;
            }
        }
        let (mut w, mut h) = (1600u32, 1000u32);
        self.reset(w, h);
        if !self.send(Event::Connected {
            name: "Demo desktop".into(),
            width: w,
            height: h,
        }) {
            return;
        }
        let mut tick = 0u64;
        let mut last_tile = None;
        while !self.closed.load(Ordering::Relaxed) {
            let (pointer, mask, resize) = {
                let mut s = self.state.lock().unwrap();
                (s.pointer, s.mask, s.resize.take())
            };
            if let Some((nw, nh)) = resize {
                (w, h) = (nw.clamp(200, 8192), nh.clamp(200, 8192));
                self.reset(w, h);
                last_tile = None;
                if !self.send(Event::Resized {
                    width: w,
                    height: h,
                }) {
                    return;
                }
            }
            // Cursor: an arrow over the left half, a text beam over the right.
            let shape = u8::from(u32::from(pointer.0) > w / 2);
            let changed = {
                let mut s = self.state.lock().unwrap();
                let changed = s.shape != Some(shape);
                s.shape = Some(shape);
                changed
            };
            if changed
                && !self.send(Event::CursorChanged(if shape == 0 {
                    arrow_cursor()
                } else {
                    beam_cursor()
                }))
            {
                return;
            }
            {
                let mut fb = self.fb.lock().unwrap();
                // A tile bouncing along the bottom, repainting only what moved.
                let t = tick as f32 / 30.0;
                let tile = 120u32;
                let x = ((t.sin() * 0.5 + 0.5) * (w - tile) as f32) as u32;
                let y = h - tile - 40;
                if let Some((ox, oy)) = last_tile {
                    paint_background(&mut fb, ox, oy, tile, tile);
                }
                let hue = (tick % 360) as f32;
                fill(&mut fb, x, y, tile, tile, hsv(hue, 0.6, 0.95));
                last_tile = Some((x, y));
                // The pointer as the server sees it: a crosshair, red while a button is down.
                let color = if mask & 0b111 != 0 {
                    0xffe0_4050
                } else {
                    0xff20_2020
                };
                let (px, py) = (
                    u32::from(pointer.0).min(w - 1),
                    u32::from(pointer.1).min(h - 1),
                );
                fill(&mut fb, px.saturating_sub(6), py, 13, 1, color);
                fill(&mut fb, px, py.saturating_sub(6), 1, 13, color);
                fb.generation += 1;
            }
            if self.tx.is_closed() {
                return;
            }
            let _ = self.tx.try_send(Event::FrameUpdated);
            tick += 1;
            std::thread::sleep(Duration::from_millis(33));
        }
        self.send(Event::Disconnected(None));
    }

    fn reset(&self, w: u32, h: u32) {
        let mut fb = self.fb.lock().unwrap();
        fb.width = w;
        fb.height = h;
        fb.pixels = vec![0; (w * h) as usize];
        paint_background(&mut fb, 0, 0, w, h);
        // A "window" with a title bar, to give the desktop some structure.
        let (ww, wh) = (w / 2, h / 2);
        let (wx, wy) = (w / 8, h / 8);
        fill(&mut fb, wx, wy, ww, wh, 0xfff4_f4f2);
        fill(&mut fb, wx, wy, ww, 28, 0xff2d_2f3a);
        for (i, c) in [0xffff_5f57u32, 0xfffe_bc2e, 0xff28_c840]
            .into_iter()
            .enumerate()
        {
            fill(&mut fb, wx + 12 + i as u32 * 18, wy + 9, 10, 10, c);
        }
        // Lines of "text".
        for row in 0..12 {
            let len = ww * (40 + (row * 37 % 50)) / 100;
            fill(&mut fb, wx + 24, wy + 56 + row * 22, len, 8, 0xffc8_c8cc);
        }
        // Pixel-exact corner marks, to check 1:1 and the edges.
        for (x, y) in [(0, 0), (w - 8, 0), (0, h - 8), (w - 8, h - 8)] {
            fill(&mut fb, x, y, 8, 8, 0xffff_ffff);
        }
        fb.generation += 1;
    }

    fn pointer(&self, x: u16, y: u16, mask: u8) {
        let mut s = self.state.lock().unwrap();
        s.pointer = (x, y);
        if mask & 0b1111000 != 0 {
            log::info!("demo: wheel {mask:#09b} at {x},{y}");
        }
        if mask != s.mask {
            log::info!("demo: buttons {mask:#09b} at {x},{y}");
        }
        s.mask = mask;
    }

    fn resize(&self, w: u32, h: u32) {
        log::info!("demo: resize to {w}x{h}");
        self.state.lock().unwrap().resize = Some((w, h));
    }
}

fn background_at(fb: &Framebuffer, x: u32, y: u32) -> u32 {
    // A calm diagonal gradient.
    let t = (x + y) as f32 / (fb.width + fb.height).max(1) as f32;
    let lerp = |a: f32, b: f32| (a + (b - a) * t) as u32;
    0xff00_0000 | lerp(36.0, 70.0) << 16 | lerp(52.0, 46.0) << 8 | lerp(86.0, 110.0)
}

fn paint_background(fb: &mut Framebuffer, x0: u32, y0: u32, w: u32, h: u32) {
    for y in y0..(y0 + h).min(fb.height) {
        for x in x0..(x0 + w).min(fb.width) {
            let c = background_at(fb, x, y);
            let i = (y * fb.width + x) as usize;
            fb.pixels[i] = c;
        }
    }
}

fn fill(fb: &mut Framebuffer, x0: u32, y0: u32, w: u32, h: u32, color: u32) {
    let width = fb.width;
    for y in y0..(y0 + h).min(fb.height) {
        let start = (y * width + x0.min(width)) as usize;
        let end = (y * width + (x0 + w).min(width)) as usize;
        fb.pixels[start..end].fill(color);
    }
}

fn hsv(h: f32, s: f32, v: f32) -> u32 {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to = |v: f32| ((v + m) * 255.0) as u32;
    0xff00_0000 | to(r) << 16 | to(g) << 8 | to(b)
}

/// Builds an RGBA cursor from ASCII art: `#` outline, `.` fill, space clear.
fn cursor_from_art(art: &[&str], hotspot: (u32, u32), fill: [u8; 4]) -> Cursor {
    let h = art.len() as u32;
    let w = art.iter().map(|r| r.len()).max().unwrap_or(0) as u32;
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for (y, row) in art.iter().enumerate() {
        for (x, ch) in row.chars().enumerate() {
            let px = match ch {
                '#' => [20, 20, 24, 255],
                '.' => fill,
                _ => continue,
            };
            let i = (y * w as usize + x) * 4;
            rgba[i..i + 4].copy_from_slice(&px);
        }
    }
    Cursor {
        width: w,
        height: h,
        hotspot_x: hotspot.0,
        hotspot_y: hotspot.1,
        rgba,
    }
}

/// The demo's arrow is orange, so it's easy to tell from the system cursor.
pub fn arrow_cursor() -> Cursor {
    const ART: &[&str] = &[
        "#",
        "##",
        "#.#",
        "#..#",
        "#...#",
        "#....#",
        "#.....#",
        "#......#",
        "#.......#",
        "#........#",
        "#.........#",
        "#......####",
        "#...#..#",
        "#..##..#",
        "#.#  #..#",
        "##   #..#",
        "#     #..#",
        "      #..#",
        "       ##",
    ];
    cursor_from_art(ART, (0, 0), [255, 158, 100, 255])
}

/// A plain arrow, for when the system cursor is hidden and there's no
/// server shape to draw.
pub fn plain_arrow() -> Cursor {
    let mut c = arrow_cursor();
    for px in c.rgba.as_chunks_mut::<4>().0 {
        if px[3] != 0 && px[0] != 20 {
            *px = [250, 250, 250, 255];
        }
    }
    c
}

pub fn beam_cursor() -> Cursor {
    const ART: &[&str] = &[
        "###.###", "#..#..#", "###.###", "  #.#", "  #.#", "  #.#", "  #.#", "  #.#", "  #.#",
        "  #.#", "  #.#", "  #.#", "  #.#", "###.###", "#..#..#", "###.###",
    ];
    cursor_from_art(ART, (3, 8), [255, 158, 100, 255])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for(rx: &async_channel::Receiver<Event>, pred: impl Fn(&Event) -> bool) -> Event {
        loop {
            let e = rx.recv_blocking().expect("channel open");
            if pred(&e) {
                return e;
            }
        }
    }

    #[test]
    fn demo_requires_and_checks_the_password() {
        let (_, rx) = connect(Config::default(), Some(DemoAuth::Password));
        assert!(matches!(
            rx.recv_blocking().unwrap(),
            Event::Disconnected(Some(Error::CredentialsRequired(CredentialKind::Password)))
        ));
        let config = Config {
            password: Some("nope".into()),
            ..Default::default()
        };
        let (_, rx) = connect(config, Some(DemoAuth::Password));
        assert!(matches!(
            rx.recv_blocking().unwrap(),
            Event::Disconnected(Some(Error::AuthFailed(_)))
        ));
    }

    #[test]
    fn demo_session_draws_and_closes() {
        let config = Config {
            password: Some(DEMO_PASSWORD.into()),
            ..Default::default()
        };
        let (remote, rx) = connect(config, Some(DemoAuth::Password));
        assert!(matches!(
            wait_for(&rx, |e| matches!(e, Event::Connected { .. })),
            Event::Connected { width: 1600, .. }
        ));
        wait_for(&rx, |e| matches!(e, Event::FrameUpdated));
        let fb = remote.framebuffer().unwrap();
        {
            let fb = fb.lock().unwrap();
            assert_eq!(fb.pixels.len(), (fb.width * fb.height) as usize);
            assert!(
                fb.pixels.iter().all(|p| p >> 24 == 0xff),
                "alpha is always opaque"
            );
        }
        remote.request_resize(800, 600);
        assert!(matches!(
            wait_for(&rx, |e| matches!(e, Event::Resized { .. })),
            Event::Resized {
                width: 800,
                height: 600
            }
        ));
        remote.close();
        assert!(matches!(
            wait_for(&rx, |e| matches!(e, Event::Disconnected(_))),
            Event::Disconnected(None)
        ));
    }

    #[test]
    fn cursors_are_well_formed() {
        for c in [arrow_cursor(), beam_cursor()] {
            assert_eq!(c.rgba.len() as u32, c.width * c.height * 4);
            assert!(c.hotspot_x < c.width && c.hotspot_y < c.height);
        }
    }
}
