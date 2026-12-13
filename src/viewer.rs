//! A viewer window: one remote screen.
//!
//! Drawing: each `FrameUpdated` marks the frame stale; the next render copies
//! the framebuffer into a new `RenderImage` and drops the previous one from
//! the sprite atlas (`Window::drop_image`), so GPU memory stays flat.
//!
//! The pointer: GPUI has no "no cursor" style. Its only way to hide the
//! system cursor is the hide-while-typing feature, which lasts until the
//! pointer next moves. While a server cursor shape is known and the pointer
//! is over the remote screen, the viewer triggers that after every motion and
//! draws the server's shape itself, but only while the platform reports the
//! system cursor hidden. So exactly one pointer shows: if hiding doesn't work,
//! the system cursor simply stays.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    App, AppContext, Bounds, ClickEvent, ClipboardItem, Context, Corners, CursorHideMode,
    DispatchPhase, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Global,
    InteractiveElement, IntoElement, KeyBinding, KeyDownEvent, KeyUpEvent, Keystroke,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, PlatformInput, Point, Render, RenderImage, ScrollDelta,
    ScrollEvent, SharedString, StatefulInteractiveElement, Styled, Subscription, Task, WeakEntity,
    Window, WindowId, actions, canvas, div, point, prelude::FluentBuilder, px, size,
};
use gpui_component::{
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
    switch::Switch,
};
use rfb::{CredentialKind, Error, Event, buttons};

use crate::{
    app::{AppState, with_secrets},
    geometry::{self, Placement, Rect, Wheel},
    keymap::{self, KeyTracker, Mods},
    remote::{self, Remote},
    secrets::Login,
    store::Connection,
    theme::{Look, with_alpha},
    ui,
};

const CONTEXT: &str = "Viewer";
const TOOLBAR_HEIGHT: f32 = 44.0;
/// The synthetic key that asks GPUI to hide the system cursor.
const HIDE_CURSOR_KEY: &str = "omavnc-hide-cursor";
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(300);

actions!(viewer, [Confirm, Dismiss]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", Confirm, Some(CONTEXT)),
        KeyBinding::new("escape", Dismiss, Some(CONTEXT)),
        KeyBinding::new("escape", Dismiss, Some("Viewer > Input")),
    ]);
    // Keys for the remote go there before any binding can claim them.
    cx.intercept_keystrokes(|event, window, cx| {
        let Some(viewer) = Registry::viewer(window.window_handle().window_id(), cx) else {
            return;
        };
        let consumed = viewer.update(cx, |v, cx| {
            v.intercept_key_down(&event.keystroke, window, cx)
        });
        if consumed {
            cx.stop_propagation();
        }
    })
    .detach();
}

/// Viewer windows, for routing intercepted keys.
#[derive(Default)]
struct Registry(HashMap<WindowId, WeakEntity<Viewer>>);

impl Global for Registry {}

impl Registry {
    fn viewer(id: WindowId, cx: &App) -> Option<Entity<Viewer>> {
        cx.try_global::<Registry>()?.0.get(&id)?.upgrade()
    }
}

/// Makes a viewer for `connection` in `window`, and starts connecting.
pub fn create(
    connection: Connection,
    password: Login,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Viewer> {
    window.set_window_title(&connection.name);
    let viewer = cx.new(|cx| Viewer::new(connection, password, window, cx));
    cx.default_global::<Registry>()
        .0
        .insert(window.window_handle().window_id(), viewer.downgrade());
    viewer
}

/// What the viewer asks of the window around it.
pub enum ViewerEvent {
    /// Done with this connection: back to the launcher.
    Close,
}

impl EventEmitter<ViewerEvent> for Viewer {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scale {
    Fit,
    OneToOne,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Toolbar {
    Hidden,
    /// Shown because the pointer reached the top edge.
    Hover,
    /// Opened with F8: keyboard goes to the toolbar, not the remote.
    Pinned,
}

enum State {
    Connecting,
    Prompt,
    Running,
    Ended {
        title: SharedString,
        reason: Option<SharedString>,
        error: bool,
    },
}

struct Prompt {
    kind: CredentialKind,
    username: Entity<InputState>,
    password: Entity<InputState>,
    remember: bool,
    error: Option<SharedString>,
}

struct RemoteCursor {
    image: Arc<RenderImage>,
    width: u32,
    height: u32,
    hotspot: (u32, u32),
}

pub struct Viewer {
    focus: FocusHandle,
    connection: Connection,
    /// Credentials for this session and reconnects; memory only.
    username: Option<String>,
    password: Option<String>,
    state: State,
    remote: Option<Remote>,
    _pump: Option<Task<()>>,
    closing_by_user: bool,
    pending_login: bool,
    established: bool,
    attempts: usize,
    retry_task: Option<Task<()>>,
    retry_in: Option<u64>,
    stats_task: Option<Task<()>>,
    stats_text: Option<String>,

    frame: Option<Arc<RenderImage>>,
    frame_generation: u64,
    frame_dirty: bool,
    frames_drawn: u64,
    drawing_server_cursor: bool,
    /// We asked GPUI to hide the system cursor and it may still be hidden.
    hid_system_cursor: bool,
    plain_arrow: RemoteCursor,
    fb_size: (u32, u32),
    cursor: Option<RemoteCursor>,
    placement: Option<Placement>,

    scale: Scale,
    pan: (f32, f32),
    resize_remote: bool,
    resize_task: Option<Task<()>>,
    toolbar: Toolbar,
    is_fullscreen_cached: bool,
    viewport_width: f32,

    keys: KeyTracker,
    buttons: u8,
    wheel: Wheel,
    last_sent: Option<(u16, u16)>,
    pointer: Option<Point<gpui::Pixels>>,
    last_clipboard: Option<String>,
    /// Remote clipboard text written locally before any key press or click
    /// in this viewer. Wayland only lets a client take the clipboard with
    /// the serial of a recent press, and GPUI silently skips the write
    /// without one, so it's written again on the next press.
    unconfirmed_clipboard: Option<String>,
    pressed_since_connect: bool,
    clipboard_task: Option<Task<()>>,

    prompt: Prompt,
    _subscriptions: Vec<Subscription>,
}

impl Viewer {
    fn new(
        connection: Connection,
        login: Login,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (password, pending_login) = match login {
            Login::Stored(password) => (password, false),
            Login::Entered(password) => (Some(password), true),
        };
        let focus = cx.focus_handle();
        let prompt = Prompt {
            kind: CredentialKind::Password,
            username: cx.new(|cx| InputState::new(window, cx).placeholder("Username")),
            password: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("Password")
            }),
            remember: connection.remember_password,
            error: None,
        };
        let mut subscriptions = vec![
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.sync_clipboard_soon(cx);
                } else {
                    this.release_input();
                    this.clipboard_task = None;
                    // A new local selection on return takes precedence over
                    // retrying an old remote write.
                    this.unconfirmed_clipboard = None;
                }
            }),
            cx.observe_window_bounds(window, |this, window, cx| this.schedule_resize(window, cx)),
            cx.on_release(|this, _| {
                if let Some(remote) = this.remote.take() {
                    remote.close();
                }
            }),
        ];
        for field in [&prompt.username, &prompt.password] {
            subscriptions.push(cx.subscribe_in(
                field,
                window,
                |this, _, e: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = e {
                        this.submit_prompt(window, cx);
                    }
                },
            ));
        }
        window.focus(&focus, cx);
        let mut this = Self {
            focus,
            username: connection.username.clone(),
            connection,
            password,
            state: State::Connecting,
            remote: None,
            _pump: None,
            closing_by_user: false,
            pending_login,
            established: false,
            attempts: 0,
            retry_task: None,
            retry_in: None,
            stats_task: None,
            stats_text: None,
            frame: None,
            frame_generation: 0,
            frame_dirty: false,
            frames_drawn: 0,
            drawing_server_cursor: false,
            hid_system_cursor: false,
            plain_arrow: cursor_image(remote::plain_arrow()).expect("built-in cursor"),
            fb_size: (0, 0),
            cursor: None,
            placement: None,
            scale: Scale::Fit,
            pan: (0.5, 0.5),
            resize_remote: false,
            resize_task: None,
            toolbar: Toolbar::Hidden,
            is_fullscreen_cached: false,
            viewport_width: 0.0,
            keys: KeyTracker::default(),
            buttons: 0,
            wheel: Wheel::default(),
            last_sent: None,
            pointer: None,
            last_clipboard: None,
            unconfirmed_clipboard: None,
            pressed_since_connect: false,
            clipboard_task: None,
            prompt,
            _subscriptions: subscriptions,
        };
        this.connect(window, cx);
        this
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(old) = self.remote.take() {
            old.close();
        }
        self.retry_task = None;
        self.retry_in = None;
        self.last_sent = None;
        self.last_clipboard = None;
        self.unconfirmed_clipboard = None;
        self.wheel.reset();
        let config = rfb::Config {
            disable_clipboard: !self.connection.share_clipboard,
            host: self.connection.host.clone(),
            port: self.connection.port,
            username: self.username.clone().filter(|u| !u.is_empty()),
            password: self.password.clone(),
            shared: true,
        };
        let demo = AppState::get(cx).demo;
        let (remote, events) = remote::connect(config, demo);
        self.remote = Some(remote);
        self.state = State::Connecting;
        self.closing_by_user = false;
        if let Some(old) = self.cursor.take() {
            let _ = window.drop_image(old.image);
        }
        self.keys = KeyTracker::default();
        self.buttons = 0;
        self.toolbar = Toolbar::Hidden;
        self._pump = Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let done = matches!(event, Event::Disconnected(_));
                if this
                    .update_in(cx, |this, window, cx| this.on_event(event, window, cx))
                    .is_err()
                    || done
                {
                    break;
                }
            }
        }));
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn on_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Connected {
                name,
                width,
                height,
            } => {
                log::info!("connected to {name:?}, {width}x{height}");
                self.state = State::Running;
                self.established = true;
                self.attempts = 0;
                if std::mem::take(&mut self.pending_login)
                    && self.remote.as_ref().is_some_and(Remote::authenticated)
                {
                    self.commit_login(cx);
                }
                if self.stats_text.is_some() {
                    self.start_stats(cx);
                }
                self.fb_size = (width, height);
                self.frame_dirty = true;
                window.focus(&self.focus, cx);
                self.pressed_since_connect = false;
                if window.is_window_active() {
                    self.sync_clipboard_soon(cx);
                }
                if self.resize_remote {
                    self.schedule_resize(window, cx);
                }
            }
            Event::Resized { width, height } => {
                self.fb_size = (width, height);
                self.frame_dirty = true;
            }
            Event::FrameUpdated => self.frame_dirty = true,
            Event::CursorChanged(c) => self.set_cursor(c, window),
            Event::Clipboard(_) if !self.connection.share_clipboard => {}
            Event::Clipboard(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                if !self.pressed_since_connect {
                    self.unconfirmed_clipboard = Some(text.clone());
                }
                self.last_clipboard = Some(text);
            }
            Event::Bell => {}
            Event::Disconnected(error) => self.on_disconnected(error, window, cx),
        }
        cx.notify();
    }

    fn on_disconnected(
        &mut self,
        error: Option<Error>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remote = None;
        self.stats_task = None;
        self.clipboard_task = None;
        self.resize_task = None;
        self.drop_images(window);
        if self.closing_by_user {
            cx.emit(ViewerEvent::Close);
            return;
        }
        if let Some(delay) = retry_delay(self.established, self.attempts, error.as_ref()) {
            self.attempts += 1;
            self.schedule_retry(delay, window, cx);
            return;
        }
        self.established = false;
        self.attempts = 0;
        let address = self.connection.address();
        let (title, reason, error_shown): (&str, Option<String>, bool) = match error {
            None => (
                "Disconnected",
                Some("The session was closed.".into()),
                false,
            ),
            Some(Error::CredentialsRequired(kind)) => {
                self.show_prompt(kind, None, window, cx);
                return;
            }
            Some(Error::AuthFailed(reason)) => {
                let kind = if self.username.as_deref().is_some_and(|u| !u.is_empty()) {
                    CredentialKind::UsernameAndPassword
                } else {
                    self.prompt.kind
                };
                let msg = if reason.trim().is_empty() {
                    "The server didn't accept that password.".to_string()
                } else {
                    format!("The server didn't accept that: {}", reason.trim())
                };
                self.show_prompt(kind, Some(msg), window, cx);
                return;
            }
            Some(Error::Connect(e)) => (
                "Couldn't connect",
                Some(describe_connect_error(&e, &address)),
                true,
            ),
            Some(Error::Io(e)) => (
                "Connection lost",
                Some(format!("The connection to {address} dropped ({e}).")),
                true,
            ),
            Some(Error::UnsupportedSecurity(types)) => (
                "Couldn't connect",
                Some(format!(
                    "{address} asks for a kind of security omavnc doesn't support (types {types:?}). \
                     Try enabling VNC password authentication on the server."
                )),
                true,
            ),
            Some(Error::Protocol(msg)) => ("Couldn't connect", Some(capitalize(&msg) + "."), true),
        };
        self.state = State::Ended {
            title: title.into(),
            reason: reason.map(Into::into),
            error: error_shown,
        };
        window.focus(&self.focus, cx);
    }

    fn show_prompt(
        &mut self,
        kind: CredentialKind,
        error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prompt.kind = kind;
        self.prompt.error = error.map(Into::into);
        if !self.pending_login {
            self.prompt.remember = self.connection.remember_password;
        }
        let username = self.username.clone().unwrap_or_default();
        self.prompt
            .username
            .update(cx, |s, cx| s.set_value(username.clone(), window, cx));
        self.prompt
            .password
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.state = State::Prompt;
        let needs_user = kind == CredentialKind::UsernameAndPassword && username.is_empty();
        let field = if needs_user {
            &self.prompt.username
        } else {
            &self.prompt.password
        };
        field.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn submit_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Prompt) {
            return;
        }
        let password = self.prompt.password.read(cx).value().to_string();
        let username = self.prompt.username.read(cx).value().trim().to_string();
        if self.prompt.kind == CredentialKind::UsernameAndPassword && username.is_empty() {
            self.prompt.error = Some("Enter your username.".into());
            cx.notify();
            return;
        }
        if self.prompt.kind == CredentialKind::UsernameAndPassword {
            self.username = Some(username.clone());
        }
        self.password = Some(password);
        self.pending_login = true;
        self.prompt
            .password
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.connect(window, cx);
    }

    // Called only after the server has verified this specific login. Failed
    // attempts, cancellations and unauthenticated sessions leave it alone.
    fn commit_login(&mut self, cx: &mut Context<Self>) {
        let connections = AppState::get(cx).connections.clone();
        if connections.read(cx).get(&self.connection.id) != Some(&self.connection) {
            return;
        }
        let mut updated = self.connection.clone();
        let obsolete = updated.edit_login(
            updated.host.clone(),
            updated.port,
            self.username.clone(),
            self.prompt.remember,
        );
        if updated != self.connection {
            if !connections.update(cx, |c, cx| c.upsert(updated.clone(), cx)) {
                return;
            }
            self.connection = updated;
        }
        let account = self.connection.account().to_owned();
        let password = self.password.clone().filter(|_| self.prompt.remember);
        let task = with_secrets(cx, move |s| {
            if let Some(password) = password {
                s.set(&account, &password)?;
            }
            if let Some(old) = obsolete {
                s.delete(&old)?;
            }
            Ok::<_, String>(())
        });
        cx.spawn(async move |_, cx| {
            if let Err(err) = task.await {
                connections.update(cx, |_, cx| {
                    cx.emit(crate::app::ConnectionsEvent::SaveFailed(format!(
                        "Could not update the keyring: {err}"
                    )))
                });
            }
        })
        .detach();
    }

    fn schedule_retry(&mut self, delay: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.state = State::Ended {
            title: "Connection lost".into(),
            reason: None,
            error: false,
        };
        self.retry_in = Some(delay);
        window.focus(&self.focus, cx);
        self.retry_task = Some(cx.spawn_in(window, async move |this, cx| {
            for left in (0..delay).rev() {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this
                    .update_in(cx, |this, window, cx| {
                        if left == 0 {
                            this.connect(window, cx);
                        } else {
                            this.retry_in = Some(left);
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
        }));
    }

    fn toggle_stats(&mut self, cx: &mut Context<Self>) {
        if self.stats_text.take().is_some() {
            self.stats_task = None;
        } else {
            self.start_stats(cx);
        }
        self.toolbar = Toolbar::Hidden;
        cx.notify();
    }

    fn start_stats(&mut self, cx: &mut Context<Self>) {
        let Some(remote) = &self.remote else { return };
        let mut last = (
            Instant::now(),
            self.frames_drawn,
            remote.statistics().received,
        );
        self.stats_text = Some("Measuring connection…".into());
        self.stats_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this
                    .update(cx, |this, cx| {
                        let Some(remote) = &this.remote else { return };
                        let stats = remote.statistics();
                        let elapsed = last.0.elapsed().as_secs_f64().max(0.001);
                        let fps = (this.frames_drawn - last.1) as f64 / elapsed;
                        let bytes = stats.received.saturating_sub(last.2) as f64 / elapsed;
                        let rtt = stats.rtt.map_or_else(
                            || "—".into(),
                            |d| format!("{:.1} ms", d.as_secs_f64() * 1000.0),
                        );
                        let rate = if bytes < 1048576.0 {
                            format!("{:.1} KiB/s", bytes / 1024.0)
                        } else {
                            format!("{:.1} MiB/s", bytes / 1048576.0)
                        };
                        this.stats_text = Some(format!(
                            "RTT {rtt}   ·   {fps:.0} FPS   ·   ↓ {rate}   ·   {}",
                            stats.encoding.unwrap_or("—")
                        ));
                        last = (Instant::now(), this.frames_drawn, stats.received);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        match self.state {
            State::Ended { .. } => self.connect(window, cx),
            State::Prompt => self.submit_prompt(window, cx),
            _ => {}
        }
    }

    fn dismiss(&mut self, _: &Dismiss, _: &mut Window, cx: &mut Context<Self>) {
        match self.state {
            State::Running if self.toolbar != Toolbar::Hidden => {
                self.toolbar = Toolbar::Hidden;
                cx.notify();
            }
            State::Running => {}
            _ => cx.emit(ViewerEvent::Close),
        }
    }

    fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.release_input();
        self.closing_by_user = true;
        if let Some(remote) = &self.remote {
            remote.close();
        }
        self.toolbar = Toolbar::Hidden;
        cx.notify();
    }

    fn drop_images(&mut self, window: &mut Window) {
        if let Some(old) = self.frame.take() {
            let _ = window.drop_image(old);
        }
        if let Some(old) = self.cursor.take() {
            let _ = window.drop_image(old.image);
        }
        self.frame_generation = 0;
    }

    fn set_cursor(&mut self, c: rfb::Cursor, window: &mut Window) {
        log::debug!(
            "server cursor {}x{}, hotspot {},{}",
            c.width,
            c.height,
            c.hotspot_x,
            c.hotspot_y
        );
        if let Some(old) = self.cursor.take() {
            let _ = window.drop_image(old.image);
        }
        // A zero-size cursor means the server wants the pointer hidden. We
        // never lose the pointer: the system cursor stays instead.
        self.cursor = cursor_image(c);
    }

    /// Copies a changed framebuffer into a new image and drops the old one
    /// from the sprite atlas.
    fn refresh_frame(&mut self, window: &mut Window) {
        if !self.frame_dirty {
            return;
        }
        self.frame_dirty = false;
        let Some(fb) = self.remote.as_ref().and_then(|r| r.framebuffer()) else {
            return;
        };
        let image = {
            let fb = fb.lock().unwrap_or_else(|e| e.into_inner());
            if fb.generation == self.frame_generation && self.frame.is_some() {
                return;
            }
            if fb.width == 0 || fb.height == 0 || fb.pixels.len() != (fb.width * fb.height) as usize
            {
                return;
            }
            self.frame_generation = fb.generation;
            self.fb_size = (fb.width, fb.height);
            // 0xAARRGGBB words are BGRA bytes in little-endian order, which
            // is what GPUI's images are.
            let bytes: Vec<u8> = if cfg!(target_endian = "little") {
                bytemuck::cast_slice::<u32, u8>(&fb.pixels).to_vec()
            } else {
                fb.pixels.iter().flat_map(|p| p.to_le_bytes()).collect()
            };
            image::RgbaImage::from_raw(fb.width, fb.height, bytes)
        };
        let Some(image) = image else { return };
        let new = Arc::new(RenderImage::new(vec![image::Frame::new(image)]));
        if let Some(old) = self.frame.replace(new) {
            let _ = window.drop_image(old);
        }
        self.frames_drawn += 1;
        if self.frames_drawn.is_multiple_of(100) {
            log::debug!("{} frames uploaded", self.frames_drawn);
        }
    }

    // ------------------------------------------------------------ input

    fn running(&self) -> bool {
        matches!(self.state, State::Running) && self.remote.is_some()
    }

    fn send_key(&self, keysym: u32, down: bool) {
        if let Some(r) = &self.remote {
            r.key(keysym, down);
        }
    }

    /// Key presses, before any binding sees them. Returns whether consumed.
    fn intercept_key_down(
        &mut self,
        k: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if k.key == HIDE_CURSOR_KEY {
            return true;
        }
        if !self.running() {
            return false;
        }
        let plain = !k.modifiers.modified();
        if k.key == "f8" && plain {
            self.toolbar = if self.toolbar == Toolbar::Pinned {
                Toolbar::Hidden
            } else {
                Toolbar::Pinned
            };
            if self.toolbar == Toolbar::Pinned {
                self.release_input();
            }
            cx.notify();
            return true;
        }
        if self.toolbar == Toolbar::Pinned {
            match k.key.as_str() {
                "escape" => self.toolbar = Toolbar::Hidden,
                "i" => self.toggle_stats(cx),
                "d" => self.disconnect(cx),
                "f" | "f11" => window.toggle_fullscreen(),
                "s" => self.toggle_scale(cx),
                "r" => self.toggle_resize_remote(window, cx),
                "c" => self.send_ctrl_alt_del(),
                _ => {}
            }
            cx.notify();
            return true;
        }
        self.before_remote_press(cx);
        if let Some(sym) = self.keys.down(&k.key, k.key_char.as_deref()) {
            self.send_key(sym, true);
        }
        true
    }

    fn on_key_up(&mut self, e: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(sym) = self.keys.up(&e.keystroke.key) {
            self.send_key(sym, false);
        }
        cx.stop_propagation();
    }

    fn on_modifiers(&mut self, e: &ModifiersChangedEvent, _: &mut Window, _: &mut Context<Self>) {
        if !self.running() || self.toolbar == Toolbar::Pinned {
            return;
        }
        let m = e.modifiers;
        for (sym, down) in self.keys.set_mods(Mods {
            shift: m.shift,
            control: m.control,
            alt: m.alt,
            super_: m.platform,
        }) {
            self.send_key(sym, down);
        }
    }

    /// Lets go of every key and button, so nothing sticks on the remote
    /// when focus goes elsewhere.
    fn release_input(&mut self) {
        let keys = self.keys.release_all();
        for sym in keys {
            self.send_key(sym, false);
        }
        if self.buttons != 0 {
            self.buttons = 0;
            if let (Some(r), Some((x, y))) = (&self.remote, self.last_sent) {
                r.pointer(x, y, 0);
            }
        }
        self.wheel.reset();
    }

    fn send_ctrl_alt_del(&self) {
        for (sym, down) in keymap::ctrl_alt_del() {
            self.send_key(sym, down);
        }
    }

    fn toolbar_covers(&self, pos: Point<gpui::Pixels>) -> bool {
        self.toolbar != Toolbar::Hidden && f32::from(pos.y) < TOOLBAR_HEIGHT
    }

    fn over_remote(&self, pos: Point<gpui::Pixels>) -> bool {
        self.running()
            && !self.toolbar_covers(pos)
            && self
                .placement
                .is_some_and(|p| p.rect.contains(f32::from(pos.x), f32::from(pos.y)))
    }

    fn send_pointer(&mut self, pos: Point<gpui::Pixels>) {
        let (Some(remote), Some(p)) = (&self.remote, self.placement) else {
            return;
        };
        let (x, y) = p.fb_point(f32::from(pos.x), f32::from(pos.y));
        remote.pointer(x, y, self.buttons);
        self.last_sent = Some((x, y));
    }

    fn mouse_move(&mut self, e: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.pointer = Some(e.position);
        if !self.running() {
            return;
        }
        let y = f32::from(e.position.y);
        if y <= 2.0 && self.toolbar == Toolbar::Hidden && self.buttons == 0 {
            self.toolbar = Toolbar::Hover;
        } else if self.toolbar == Toolbar::Hover && y > TOOLBAR_HEIGHT + 28.0 {
            self.toolbar = Toolbar::Hidden;
        }
        if self.buttons != 0 || self.over_remote(e.position) {
            self.send_pointer(e.position);
        }
        self.update_system_cursor(window, cx);
        cx.notify();
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.pointer = Some(e.position);
        if !self.over_remote(e.position) {
            return;
        }
        let bit = match e.button {
            MouseButton::Left => buttons::LEFT,
            MouseButton::Middle => buttons::MIDDLE,
            MouseButton::Right => buttons::RIGHT,
            MouseButton::Navigate(_) => return,
        };
        if self.toolbar == Toolbar::Pinned {
            self.toolbar = Toolbar::Hidden;
        }
        window.focus(&self.focus, cx);
        self.before_remote_press(cx);
        self.buttons |= bit;
        self.send_pointer(e.position);
        cx.notify();
    }

    fn mouse_up(&mut self, e: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let bit = match e.button {
            MouseButton::Left => buttons::LEFT,
            MouseButton::Middle => buttons::MIDDLE,
            MouseButton::Right => buttons::RIGHT,
            MouseButton::Navigate(_) => return,
        };
        if self.buttons & bit == 0 {
            return;
        }
        self.buttons &= !bit;
        self.send_pointer(e.position);
        cx.notify();
    }

    fn scroll(&mut self, e: &ScrollEvent, _: &mut Window, _: &mut Context<Self>) {
        if !self.over_remote(e.position) {
            return;
        }
        let clicks = match e.delta {
            ScrollDelta::Lines(d) => self.wheel.add_lines(d.x, d.y),
            ScrollDelta::Pixels(d) => self.wheel.add_pixels(f32::from(d.x), f32::from(d.y)),
        };
        let (Some(remote), Some(p)) = (&self.remote, self.placement) else {
            return;
        };
        let (x, y) = p.fb_point(f32::from(e.position.x), f32::from(e.position.y));
        for bit in clicks {
            remote.pointer(x, y, self.buttons | bit);
            remote.pointer(x, y, self.buttons);
        }
        self.last_sent = Some((x, y));
    }

    fn wants_remote_cursor(&self) -> bool {
        self.cursor.is_some() && self.pointer.is_some_and(|p| self.over_remote(p))
    }

    /// Hides the system cursor while the server's shape is drawn instead.
    fn update_system_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.wants_remote_cursor() || !cx.is_cursor_visible() {
            return;
        }
        let this = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let still_wanted = this
                .upgrade()
                .is_some_and(|v| v.read(cx).wants_remote_cursor());
            if !still_wanted || !cx.is_cursor_visible() {
                return;
            }
            // GPUI hides the cursor on typing until the pointer moves; a
            // synthetic key (ignored by the interceptor) triggers that.
            let previous = cx.cursor_hide_mode();
            cx.set_cursor_hide_mode(CursorHideMode::OnTyping);
            window.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: Keystroke {
                        modifiers: window.modifiers(),
                        key: HIDE_CURSOR_KEY.into(),
                        key_char: Some(String::new()),
                    },
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
            cx.set_cursor_hide_mode(previous);
            let hidden = !cx.is_cursor_visible();
            if let Some(v) = this.upgrade() {
                v.update(cx, |this, cx| {
                    this.hid_system_cursor |= hidden;
                    cx.notify();
                });
            }
        });
    }

    // ------------------------------------------------------------ view options

    fn toggle_scale(&mut self, cx: &mut Context<Self>) {
        self.scale = if self.scale == Scale::Fit {
            Scale::OneToOne
        } else {
            Scale::Fit
        };
        self.pan = (0.5, 0.5);
        cx.notify();
    }

    fn toggle_resize_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let can = self.remote.as_ref().is_some_and(|r| r.can_resize());
        self.resize_remote = can && !self.resize_remote;
        if self.resize_remote {
            self.schedule_resize(window, cx);
        }
        cx.notify();
    }

    /// Asks the server to match the window, once resizing has settled.
    fn schedule_resize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.resize_remote || !self.running() {
            return;
        }
        let this = cx.entity().downgrade();
        self.resize_task = Some(cx.spawn_in(window, async move |_, cx| {
            cx.background_executor().timer(RESIZE_DEBOUNCE).await;
            this.update_in(cx, |this, window, _| {
                let size = window.viewport_size();
                let scale = window.scale_factor();
                let (w, h) = (
                    (f32::from(size.width) * scale).round() as u32,
                    (f32::from(size.height) * scale).round() as u32,
                );
                if let Some(r) = &this.remote
                    && this.resize_remote
                    && (w, h) != this.fb_size
                {
                    log::info!("asking the server for {w}x{h}");
                    r.request_resize(w, h);
                }
            })
            .ok();
        }));
    }

    /// Runs before a key press or click goes to the remote: the remote
    /// gets the current local clipboard first, so a paste there (Ctrl+V, a
    /// menu, a middle click) uses it. GPUI caches the read per selection,
    /// so this only reads a pipe when the clipboard has actually changed.
    fn before_remote_press(&mut self, cx: &mut Context<Self>) {
        if !self.connection.share_clipboard {
            return;
        }
        self.pressed_since_connect = true;
        if let Some(text) = self.unconfirmed_clipboard.take() {
            // Reading now would still see the old selection (the compositor
            // hasn't confirmed ours yet) and send it back over the remote's.
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            return;
        }
        self.sync_clipboard_to_remote(cx);
    }

    /// Syncs the local clipboard after the compositor has had a moment to
    /// tell us what's on it.
    fn sync_clipboard_soon(&mut self, cx: &mut Context<Self>) {
        if !self.connection.share_clipboard || !self.running() {
            return;
        }
        self.clipboard_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            this.update(cx, |this, cx| this.sync_clipboard_to_remote(cx))
                .ok();
        }));
    }

    fn sync_clipboard_to_remote(&mut self, cx: &mut Context<Self>) {
        if !self.connection.share_clipboard
            || !self.running()
            || self.unconfirmed_clipboard.is_some()
        {
            return;
        }
        let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else {
            return;
        };
        if self.last_clipboard.as_ref() != Some(&text) {
            if let Some(r) = &self.remote {
                r.clipboard(&text);
            }
            self.last_clipboard = Some(text);
        }
    }

    fn update_placement(&mut self, window: &mut Window) {
        let (fw, fh) = self.fb_size;
        let vp = window.viewport_size();
        let area = Rect {
            x: 0.0,
            y: 0.0,
            w: f32::from(vp.width),
            h: f32::from(vp.height),
        };
        let placement = match self.scale {
            Scale::Fit => Placement::fit(area, fw, fh),
            Scale::OneToOne => {
                // Edge panning: the pointer near an edge scrolls that way.
                let p = Placement::one_to_one(area, fw, fh, window.scale_factor(), self.pan);
                if let Some(pos) = self.pointer.filter(|_| self.running()) {
                    let over = |content: f32, avail: f32| content - avail;
                    let (ox, oy) = (over(p.rect.w, area.w), over(p.rect.h, area.h));
                    let speed =
                        |pos: f32, len: f32| geometry::edge_pan_speed(pos, 0.0, len, 56.0, 22.0);
                    let mut moved = false;
                    if ox > 0.0 {
                        let v = speed(f32::from(pos.x), area.w);
                        if v != 0.0 {
                            self.pan.0 = (self.pan.0 + v / ox).clamp(0.0, 1.0);
                            moved = true;
                        }
                    }
                    if oy > 0.0 && !self.toolbar_covers(pos) {
                        let v = speed(f32::from(pos.y), area.h);
                        if v != 0.0 {
                            self.pan.1 = (self.pan.1 + v / oy).clamp(0.0, 1.0);
                            moved = true;
                        }
                    }
                    if moved {
                        window.request_animation_frame();
                    }
                }
                Placement::one_to_one(area, fw, fh, window.scale_factor(), self.pan)
            }
        };
        let changed = self.placement != Some(placement);
        self.placement = Some(placement);
        // The picture moved under a still pointer: tell the server where it is now.
        if changed
            && self.buttons == 0
            && self.scale == Scale::OneToOne
            && let Some(pos) = self.pointer.filter(|p| self.over_remote(*p))
        {
            self.send_pointer(pos);
        }
    }
}

impl Focusable for Viewer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// A server cursor as a GPUI image (BGRA). `None` for an empty or malformed one.
fn cursor_image(c: rfb::Cursor) -> Option<RemoteCursor> {
    if c.width == 0 || c.height == 0 || c.rgba.len() != (c.width * c.height * 4) as usize {
        return None;
    }
    let mut bgra = c.rgba;
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(c.width, c.height, bgra)?;
    Some(RemoteCursor {
        image: Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])),
        width: c.width,
        height: c.height,
        hotspot: (c.hotspot_x.min(c.width - 1), c.hotspot_y.min(c.height - 1)),
    })
}

fn describe_connect_error(e: &std::io::Error, address: &str) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        ConnectionRefused => {
            format!("Nothing is accepting connections at {address}. Is the VNC server running?")
        }
        TimedOut | WouldBlock => format!(
            "{address} didn't answer. Check the address, and that you're on the right network."
        ),
        NotFound => format!("Couldn't find {address}. Check the host name."),
        HostUnreachable | NetworkUnreachable => {
            format!("{address} can't be reached from this network.")
        }
        _ if e.to_string().contains("lookup") || e.to_string().contains("resolve") => {
            format!("Couldn't find {address}. Check the host name.")
        }
        _ => format!("Couldn't connect to {address}: {e}."),
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------- rendering

impl Viewer {
    fn render_surface(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let frame = self.frame.clone();
        let placement = self.placement;
        let view = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _cx| {
                if let (Some(frame), Some(p)) = (frame, placement) {
                    let r = p.rect;
                    let image_bounds = Bounds {
                        origin: point(px(r.x), px(r.y)),
                        size: size(px(r.w), px(r.h)),
                    };
                    let _ = window.paint_image(
                        bounds,
                        image_bounds,
                        Corners::default(),
                        frame,
                        0,
                        false,
                    );
                }
                let on = |view: &WeakEntity<Viewer>| view.clone();
                let v = on(&view);
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        v.update(cx, |this, cx| this.mouse_move(e, window, cx)).ok();
                    }
                });
                let v = on(&view);
                window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        v.update(cx, |this, cx| this.mouse_down(e, window, cx)).ok();
                    }
                });
                let v = on(&view);
                window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        v.update(cx, |this, cx| this.mouse_up(e, window, cx)).ok();
                    }
                });
                let v = on(&view);
                window.on_mouse_event(move |e: &ScrollEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        v.update(cx, |this, cx| this.scroll(e, window, cx)).ok();
                    }
                });
                let v = on(&view);
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        v.update(cx, |this, cx| {
                            this.pointer = None;
                            cx.notify();
                        })
                        .ok();
                    }
                });
            },
        )
        .size_full()
    }

    /// The pointer we draw ourselves: whenever we have hidden the system
    /// cursor, something is drawn in its place — the server's shape, or a
    /// plain arrow if there is none (say the session just ended), until the
    /// pointer moves and the system cursor comes back.
    fn render_pointer(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let system_hidden = self.hid_system_cursor && !cx.is_cursor_visible();
        if !system_hidden {
            self.hid_system_cursor = false;
        }
        let shape = match (&self.cursor, self.placement) {
            (Some(c), Some(p)) => Some((c.image.clone(), c.width, c.height, c.hotspot, p.scale())),
            _ => Some((
                self.plain_arrow.image.clone(),
                self.plain_arrow.width,
                self.plain_arrow.height,
                self.plain_arrow.hotspot,
                1.0,
            )),
        }
        .filter(|_| system_hidden);
        let drawn = shape.is_some() && self.pointer.is_some();
        if drawn != self.drawing_server_cursor {
            self.drawing_server_cursor = drawn;
            log::debug!(
                "pointer: {}",
                if drawn {
                    "system cursor hidden, drawing the server's shape"
                } else {
                    "system cursor"
                }
            );
        }
        let pointer = self.pointer;
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if let (Some((image, w, h, (hx, hy), s)), Some(pos)) = (shape, pointer) {
                    // Scaled with the picture, hotspot on the pointer.
                    let origin = point(pos.x - px(hx as f32 * s), pos.y - px(hy as f32 * s));
                    let cb = Bounds {
                        origin,
                        size: size(px(w as f32 * s), px(h as f32 * s)),
                    };
                    let _ = window.paint_image(bounds, cb, Corners::default(), image, 0, false);
                }
            },
        )
        .absolute()
        .inset_0()
    }

    fn render_toolbar(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = &look.palette;
        let pinned = self.toolbar == Toolbar::Pinned;
        let can_resize = self.remote.as_ref().is_some_and(|r| r.can_resize());
        // A control, with its key while the toolbar has the keyboard.
        let item = |el: gpui::AnyElement, k: &'static str| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(3.0))
                .child(el)
                .when(pinned, |d| d.child(ui::kbd(k, look)))
        };
        let divider = || {
            div()
                .w(px(1.0))
                .h(px(18.0))
                .mx(px(6.0))
                .bg(look.c(p.selection))
        };
        let segment = |id: &'static str, label: &'static str, active: bool, scale: Scale| {
            div()
                .id(id)
                .px(px(9.0))
                .py(px(3.0))
                .cursor_pointer()
                .rounded(look.radius_sm())
                .when(active, |d| {
                    d.bg(look.c(p.selection))
                        .text_color(look.c(p.bright_foreground))
                })
                .when(!active, |d| {
                    d.text_color(look.c(p.dark_foreground))
                        .hover(|s| s.text_color(look.c(p.foreground)))
                })
                .child(label)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if this.scale != scale {
                        this.toggle_scale(cx);
                    }
                }))
        };
        let scale = div()
            .flex()
            .flex_row()
            .p(px(2.0))
            .gap(px(2.0))
            .rounded(look.radius_sm())
            .border_1()
            .border_color(look.c(p.selection))
            .child(segment(
                "tb-fit",
                "Fit",
                self.scale == Scale::Fit,
                Scale::Fit,
            ))
            .child(segment(
                "tb-1to1",
                "1:1",
                self.scale == Scale::OneToOne,
                Scale::OneToOne,
            ));
        let (w, h) = self.fb_size;
        // Narrow windows drop the extras so the controls always fit.
        let roomy = self.viewport_width >= 1080.0;
        let compact = self.viewport_width < 850.0;
        div()
            .id("toolbar")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(TOOLBAR_HEIGHT))
            .px(px(16.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(if compact { 5.0 } else { 10.0 }))
            .bg(with_alpha(look.c(p.dark_background), 0.96))
            .border_b_1()
            .border_color(look.c(p.selection))
            .text_color(look.c(p.foreground))
            .when(self.viewport_width >= 730.0, |d| {
                d.child(
                    div()
                        .size(px(7.0))
                        .flex_none()
                        .bg(look.c(p.accent))
                        .rounded(look.radius_sm()),
                )
                .child(
                    div()
                        .text_color(look.c(p.bright_foreground))
                        .font_weight(FontWeight::MEDIUM)
                        .min_w_0()
                        .truncate()
                        .child(self.connection.name.clone()),
                )
            })
            .when(roomy, |d| {
                d.child(
                    div()
                        .text_color(look.c(p.dark_foreground))
                        .child(format!("{w}×{h}")),
                )
            })
            .child(ui::spacer())
            .child(item(scale.into_any_element(), "S"))
            .when(can_resize, |d| {
                d.child(item(
                    Switch::new("tb-resize")
                        .checked(self.resize_remote)
                        .label(if roomy { "Resize remote" } else { "Resize" })
                        .on_click(cx.listener(|this, _: &bool, window, cx| {
                            this.toggle_resize_remote(window, cx)
                        }))
                        .into_any_element(),
                    "R",
                ))
            })
            .when(!compact, |d| d.child(divider()))
            .child(item(
                Button::new("tb-stats")
                    .ghost()
                    .label("Stats")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_stats(cx)))
                    .into_any_element(),
                "I",
            ))
            .child(item(
                Button::new("tb-cad")
                    .ghost()
                    .label("Ctrl+Alt+Del")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, _| this.send_ctrl_alt_del()))
                    .into_any_element(),
                "C",
            ))
            .child(item(
                Button::new("tb-full")
                    .ghost()
                    .label(match (self.is_fullscreen_cached, roomy) {
                        (true, true) => "Exit full screen",
                        (true, false) => "Windowed",
                        (false, true) => "Full screen",
                        (false, false) => "Full",
                    })
                    .on_click(
                        cx.listener(|_, _: &ClickEvent, window, _| window.toggle_fullscreen()),
                    )
                    .into_any_element(),
                "F",
            ))
            .when(!compact, |d| d.child(divider()))
            .child(item(
                Button::new("tb-disconnect")
                    .danger()
                    .label("Disconnect")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.disconnect(cx)))
                    .into_any_element(),
                "D",
            ))
            .when(roomy, |d| {
                d.child(div().pl(px(8.0)).child(ui::hint(
                    &["F8"],
                    if pinned { "Close" } else { "Keys" },
                    look,
                )))
            })
    }

    fn render_status(&self, look: &Look, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let p = &look.palette;
        let name = self.connection.name.clone();
        let address = self.connection.address();
        let el = match &self.state {
            State::Running => return None,
            State::Connecting => ui::card(look)
                .w(px(420.0))
                .p(px(28.0))
                .gap(px(10.0))
                .child(div().h(px(2.0)).w(px(40.0)).bg(look.c(p.accent)))
                .child(
                    div()
                        .pt(px(8.0))
                        .text_size(look.text_scaled(1.35))
                        .text_color(look.c(p.bright_foreground))
                        .child(format!("Connecting to {name}")),
                )
                .child(div().text_color(look.c(p.dark_foreground)).child(address))
                .child(div().pt(px(12.0)).child(ui::hint(&["Esc"], "Cancel", look)))
                .into_any_element(),
            State::Prompt => {
                let pr = &self.prompt;
                let needs_user = pr.kind == CredentialKind::UsernameAndPassword;
                ui::card(look)
                    .w(px(440.0))
                    .p(px(28.0))
                    .gap(px(16.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(look.text_scaled(1.35))
                                    .text_color(look.c(p.bright_foreground))
                                    .child(format!("Sign in to {name}")),
                            )
                            .child(div().text_color(look.c(p.dark_foreground)).child(
                                if needs_user {
                                    format!("{address} needs a username and password.")
                                } else {
                                    format!("{address} needs a password.")
                                },
                            )),
                    )
                    .when(needs_user, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(7.0))
                                .child(ui::eyebrow("Username", look))
                                .child(Input::new(&pr.username)),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(7.0))
                            .child(ui::eyebrow("Password", look))
                            .child(Input::new(&pr.password).mask_toggle()),
                    )
                    .child(
                        Switch::new("prompt-remember")
                            .checked(pr.remember)
                            .label("Remember password")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.prompt.remember = *checked;
                                cx.notify();
                            })),
                    )
                    .when_some(pr.error.clone(), |d, e| d.child(ui::error_text(e, look)))
                    .child(
                        div()
                            .pt(px(4.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                Button::new("prompt-ok")
                                    .primary()
                                    .label("Connect")
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.submit_prompt(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("prompt-cancel")
                                    .ghost()
                                    .label("Cancel")
                                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                        cx.emit(ViewerEvent::Close)
                                    })),
                            )
                            .child(ui::spacer())
                            .child(ui::hint(&["Enter"], "Connect", look)),
                    )
                    .into_any_element()
            }
            State::Ended {
                title,
                reason,
                error,
            } => ui::card(look)
                .w(px(460.0))
                .p(px(28.0))
                .gap(px(14.0))
                .child(
                    div()
                        .text_size(look.text_scaled(1.35))
                        .text_color(look.c(p.bright_foreground))
                        .child(title.clone()),
                )
                .child(
                    div()
                        .text_color(look.c(p.dark_foreground))
                        .child(format!("{name} · {address}")),
                )
                .when_some(self.retry_in, |d, secs| {
                    d.child(div().text_color(look.c(p.accent)).child(format!(
                        "Reconnecting in {secs}s · Attempt {} of {}",
                        self.attempts,
                        RETRY_DELAYS.len()
                    )))
                })
                .when_some(reason.clone(), |d, r| {
                    d.child(if *error {
                        ui::error_text(r, look)
                    } else {
                        div().text_color(look.c(p.foreground)).child(r)
                    })
                })
                .child(
                    div()
                        .pt(px(8.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            Button::new("reconnect")
                                .primary()
                                .label("Reconnect")
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.connect(window, cx)
                                })),
                        )
                        .child(Button::new("close").ghost().label("Close").on_click(
                            cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ViewerEvent::Close)),
                        ))
                        .child(ui::spacer())
                        .child(ui::hint(&["Enter"], "Reconnect", look))
                        .child(ui::hint(&["Esc"], "Close", look)),
                )
                .into_any_element(),
        };
        Some(el)
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = Look::get(cx).clone();
        let p = look.palette.clone();
        self.is_fullscreen_cached = window.is_fullscreen();
        self.viewport_width = f32::from(window.viewport_size().width);
        self.refresh_frame(window);
        self.update_placement(window);
        let status = self.render_status(&look, cx);
        let toolbar = (self.running() && self.toolbar != Toolbar::Hidden)
            .then(|| self.render_toolbar(&look, cx));

        let pointer = self.render_pointer(cx);
        div()
            .id("viewer")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::dismiss))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_modifiers_changed(cx.listener(Self::on_modifiers))
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(look.surface(p.background))
            .text_color(look.c(p.foreground))
            .font_family(look.font.clone())
            .text_size(look.text())
            .child(self.render_surface(cx))
            .children(toolbar)
            .when_some(
                self.stats_text.as_ref().filter(|_| self.running()),
                |d, stats| {
                    d.child(
                        div()
                            .absolute()
                            .bottom(px(14.0))
                            .right(px(14.0))
                            .px(px(14.0))
                            .py(px(8.0))
                            .rounded(look.radius_sm())
                            .bg(with_alpha(look.c(p.dark_background), 0.94))
                            .text_color(look.c(p.bright_foreground))
                            .child(stats.clone()),
                    )
                },
            )
            .when_some(status, |d, s| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(s),
                )
            })
            .child(pointer)
    }
}

const RETRY_DELAYS: &[u64] = &[1, 2, 4, 8, 15, 30, 30, 30];

fn retry_delay(established: bool, attempts: usize, error: Option<&Error>) -> Option<u64> {
    if established && matches!(error, Some(Error::Io(_) | Error::Connect(_))) {
        RETRY_DELAYS.get(attempts).copied()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_only_transport_errors_after_success_and_stops() {
        let lost = Error::Io(std::io::ErrorKind::UnexpectedEof.into());
        let refused = Error::Connect(std::io::ErrorKind::ConnectionRefused.into());
        assert_eq!(retry_delay(false, 0, Some(&refused)), None);
        assert_eq!(retry_delay(true, 0, Some(&lost)), Some(1));
        assert_eq!(retry_delay(true, 1, Some(&refused)), Some(2));
        assert_eq!(retry_delay(true, RETRY_DELAYS.len(), Some(&lost)), None);
        assert_eq!(retry_delay(true, 0, None), None);
        assert_eq!(
            retry_delay(true, 0, Some(&Error::AuthFailed(String::new()))),
            None
        );
        assert_eq!(
            retry_delay(true, 0, Some(&Error::Protocol(String::new()))),
            None
        );
    }
}
