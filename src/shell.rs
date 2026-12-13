//! The one window: the launcher, or the viewer for the connection in use.
//!
//! A single window rather than one per connection, so a tiling compositor
//! doesn't split the screen between the connection list and the remote
//! desktop. Connecting swaps the launcher out for a viewer; closing the
//! viewer swaps it back, with the launcher's selection as it was.

use gpui::{
    App, AppContext, Bounds, Context, Entity, Focusable, IntoElement, ParentElement, Render,
    Styled, Subscription, TitlebarOptions, Window, WindowBounds, WindowOptions, div, px, size,
};
use gpui_component::Root;

use crate::{
    app::with_secrets,
    launcher::{Launcher, LauncherEvent},
    secrets::Login,
    store::Connection,
    theme::Look,
    viewer::{self, Viewer, ViewerEvent},
};

const TITLE: &str = "Omavnc";

/// Opens the window, on the launcher or straight into a viewer for `start`.
pub fn open(start: Option<Connection>, cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(1280.0), px(820.0)), cx);
    let options = WindowOptions {
        app_id: Some("omavnc".into()),
        window_background: Look::get(cx).background.appearance(),
        titlebar: Some(TitlebarOptions {
            title: Some(TITLE.into()),
            ..Default::default()
        }),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(640.0), px(420.0))),
        ..Default::default()
    };
    let opening = cx.open_window(options, move |window, cx| {
        let shell = cx.new(|cx| Shell::new(start, window, cx));
        // Each panel paints its own background once. A filled root would
        // obscure the desktop or compound the alpha of overlapping layers.
        cx.new(|cx| Root::new(shell, window, cx).bg(gpui::transparent_black()))
    });
    // Dropping a pending open cancels it, so wait on it in the background.
    cx.foreground_executor()
        .spawn(async move {
            if let Err(e) = opening.await {
                log::error!("can't open the window: {e}");
            }
        })
        .detach();
}

pub struct Shell {
    launcher: Entity<Launcher>,
    /// The viewer on screen, if any. Dropping it ends its session.
    viewer: Option<(Entity<Viewer>, Subscription)>,
    _launcher_events: Subscription,
}

impl Shell {
    fn new(start: Option<Connection>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let launcher = cx.new(|cx| Launcher::new(window, cx));
        let launcher_events = cx.subscribe_in(
            &launcher,
            window,
            |this, _, event: &LauncherEvent, window, cx| match event {
                LauncherEvent::Connect(connection, password) => {
                    this.show_viewer(connection.clone(), password.clone(), window, cx)
                }
            },
        );
        let mut this = Self {
            launcher,
            viewer: None,
            _launcher_events: launcher_events,
        };
        this.show_launcher(window, cx);
        match start {
            Some(connection) if connection.remember_password => {
                let id = connection.account().to_owned();
                let lookup = with_secrets(cx, move |s| s.get(&id));
                cx.spawn_in(window, async move |this, cx| {
                    // Without the saved password the viewer simply asks.
                    let password = lookup.await.ok().flatten();
                    this.update_in(cx, |this, window, cx| {
                        this.show_viewer(connection, Login::Stored(password), window, cx)
                    })
                    .ok();
                })
                .detach();
            }
            Some(connection) => this.show_viewer(connection, Login::Stored(None), window, cx),
            None => {}
        }
        this
    }

    fn show_viewer(
        &mut self,
        connection: Connection,
        password: Login,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let viewer = viewer::create(connection, password, window, cx);
        let events = cx.subscribe_in(
            &viewer,
            window,
            |this, _, event: &ViewerEvent, window, cx| match event {
                ViewerEvent::Close => this.show_launcher(window, cx),
            },
        );
        self.viewer = Some((viewer, events));
        cx.notify();
    }

    fn show_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.viewer = None;
        // Full screen is for the remote desktop, not the connection list.
        if window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        window.set_window_title(TITLE);
        let focus = self.launcher.focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.set_background_appearance(Look::get(cx).background.appearance());
        div().size_full().child(match &self.viewer {
            Some((viewer, _)) => viewer.clone().into_any_element(),
            None => self.launcher.clone().into_any_element(),
        })
    }
}
