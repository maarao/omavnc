//! The launcher: saved connections on the left, the selected one's details
//! or editor on the right. Keyboard first; no bare-letter shortcuts since it
//! has text fields.

use gpui::{
    App, AppContext, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, KeyBinding, ParentElement, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, actions, div, prelude::FluentBuilder,
    px,
};
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
    switch::Switch,
};

use crate::{
    app::{AppState, Connections, ConnectionsEvent, with_secrets},
    secrets::Login,
    store::{Connection, DEFAULT_PORT},
    theme::{Look, with_alpha},
    ui,
};

const CONTEXT: &str = "Launcher";

actions!(
    launcher,
    [
        SelectPrev,
        SelectNext,
        Connect,
        NewConnection,
        EditOrSave,
        Cancel,
        Delete,
        ToggleShortcuts,
        Quit
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, Some(CONTEXT)),
        KeyBinding::new("down", SelectNext, Some(CONTEXT)),
        KeyBinding::new("enter", Connect, Some(CONTEXT)),
        KeyBinding::new("ctrl-n", NewConnection, Some(CONTEXT)),
        KeyBinding::new("ctrl-e", EditOrSave, Some(CONTEXT)),
        // Inside a text field too, so Escape always leaves the editor.
        KeyBinding::new("escape", Cancel, Some(CONTEXT)),
        KeyBinding::new("escape", Cancel, Some("Launcher > Input")),
        KeyBinding::new("delete", Delete, Some(CONTEXT)),
        KeyBinding::new("f1", ToggleShortcuts, Some(CONTEXT)),
        KeyBinding::new("ctrl-?", ToggleShortcuts, Some(CONTEXT)),
        KeyBinding::new("ctrl-shift-?", ToggleShortcuts, Some(CONTEXT)),
        KeyBinding::new("ctrl-/", ToggleShortcuts, Some(CONTEXT)),
        KeyBinding::new("ctrl-q", Quit, Some(CONTEXT)),
    ]);
}

/// What the launcher asks of the window around it.
pub enum LauncherEvent {
    /// Connect to this, with the remembered password if there is one.
    Connect(Connection, Login),
}

impl EventEmitter<LauncherEvent> for Launcher {}

#[derive(Clone, PartialEq)]
enum Mode {
    Browse,
    /// Editing an existing connection (`Some(id)`) or a new one.
    Edit(Option<String>),
    ConfirmDelete(String),
}

struct Notice {
    text: SharedString,
    error: bool,
}

struct Form {
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    share_clipboard: bool,
    remember: bool,
    /// The connection had a remembered password when editing started.
    had_saved_password: bool,
    error: Option<SharedString>,
}

pub struct Launcher {
    focus: FocusHandle,
    connections: Entity<Connections>,
    selected: Option<String>,
    mode: Mode,
    form: Form,
    notice: Option<Notice>,
    show_shortcuts: bool,
    list_scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl Launcher {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let connections = AppState::get(cx).connections.clone();
        let input = |placeholder: &str, window: &mut Window, cx: &mut Context<Self>| {
            let placeholder = placeholder.to_string();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let form = Form {
            name: input("Defaults to the host", window, cx),
            host: input("hostname or IP address", window, cx),
            port: input("5900", window, cx),
            username: input("Only if the server asks for one", window, cx),
            password: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("Asked for when connecting")
            }),
            share_clipboard: false,
            remember: false,
            had_saved_password: false,
            error: None,
        };
        let mut subscriptions = vec![
            cx.observe(&connections, |this, _, cx| {
                this.fix_selection(cx);
                cx.notify();
            }),
            cx.subscribe(
                &connections,
                |this, _, event: &ConnectionsEvent, cx| match event {
                    ConnectionsEvent::SaveFailed(text) => {
                        this.notice = Some(Notice {
                            text: text.clone().into(),
                            error: true,
                        });
                        cx.notify();
                    }
                },
            ),
        ];
        for field in [
            &form.name,
            &form.host,
            &form.port,
            &form.username,
            &form.password,
        ] {
            subscriptions.push(cx.subscribe_in(
                field,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    cx.notify();
                    if let InputEvent::PressEnter { .. } = event {
                        this.save(window, cx);
                    }
                },
            ));
        }
        let notice = connections.read(cx).load_error.clone().map(|text| Notice {
            text: text.into(),
            error: true,
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut this = Self {
            focus,
            connections,
            selected: None,
            mode: Mode::Browse,
            form,
            notice,
            show_shortcuts: false,
            list_scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        this.fix_selection(cx);
        this
    }

    fn list<'a>(&self, cx: &'a App) -> &'a [Connection] {
        self.connections.read(cx).list()
    }

    fn selected_index(&self, cx: &App) -> Option<usize> {
        let id = self.selected.as_ref()?;
        self.list(cx).iter().position(|c| &c.id == id)
    }

    fn selected_connection(&self, cx: &App) -> Option<Connection> {
        let id = self.selected.as_ref()?;
        self.connections.read(cx).get(id).cloned()
    }

    /// Keeps a valid selection after the list changes.
    fn fix_selection(&mut self, cx: &mut Context<Self>) {
        let list = self.list(cx);
        if self
            .selected
            .as_ref()
            .is_none_or(|id| !list.iter().any(|c| &c.id == id))
        {
            self.selected = list.first().map(|c| c.id.clone());
        }
    }

    fn select_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(c) = self.list(cx).get(index) {
            self.selected = Some(c.id.clone());
            self.list_scroll.scroll_to_item(index);
            self.notice = None;
            cx.notify();
        }
    }

    fn browsing(&self) -> bool {
        self.mode == Mode::Browse && !self.show_shortcuts
    }

    fn select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        if !self.browsing() {
            return;
        }
        let i = self.selected_index(cx).unwrap_or(0);
        self.select_index(i.saturating_sub(1), cx);
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        if !self.browsing() {
            return;
        }
        let i = self.selected_index(cx).map_or(0, |i| i + 1);
        let last = self.list(cx).len().saturating_sub(1);
        self.select_index(i.min(last), cx);
    }

    fn on_connect(&mut self, _: &Connect, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode.clone() {
            Mode::ConfirmDelete(id) => self.delete_now(id, window, cx),
            Mode::Edit(_) => self.save(window, cx),
            Mode::Browse if !self.show_shortcuts => self.connect(cx),
            Mode::Browse => {}
        }
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let Some(connection) = self.selected_connection(cx) else {
            return;
        };
        self.notice = None;
        if !connection.remember_password {
            cx.emit(LauncherEvent::Connect(connection, Login::Stored(None)));
            return;
        }
        let id = connection.account().to_owned();
        let lookup = with_secrets(cx, move |s| s.get(&id));
        cx.spawn(async move |this, cx| {
            let password = lookup.await;
            this.update(cx, |this, cx| {
                let password = match password {
                    Ok(p) => p,
                    Err(e) => {
                        // Still connect; the prompt will ask.
                        this.notice = Some(Notice {
                            text: format!("Couldn't read the saved password: {e}").into(),
                            error: true,
                        });
                        cx.notify();
                        None
                    }
                };
                cx.emit(LauncherEvent::Connect(connection, Login::Stored(password)));
            })
            .ok();
        })
        .detach();
    }

    fn new_connection(&mut self, _: &NewConnection, window: &mut Window, cx: &mut Context<Self>) {
        self.show_shortcuts = false;
        self.start_edit(None, window, cx);
    }

    fn edit_or_save(&mut self, _: &EditOrSave, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Edit(_) => self.save(window, cx),
            Mode::Browse => {
                if let Some(c) = self.selected_connection(cx) {
                    self.show_shortcuts = false;
                    self.start_edit(Some(c), window, cx);
                }
            }
            Mode::ConfirmDelete(_) => {}
        }
    }

    fn start_edit(
        &mut self,
        connection: Option<Connection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let f = &mut self.form;
        let (name, host, port, user) = match &connection {
            Some(c) => (
                c.name.clone(),
                c.host.clone(),
                c.port.to_string(),
                c.username.clone().unwrap_or_default(),
            ),
            None => (
                String::new(),
                String::new(),
                DEFAULT_PORT.to_string(),
                String::new(),
            ),
        };
        for (field, value) in [
            (&f.name, name),
            (&f.host, host),
            (&f.port, port),
            (&f.username, user),
            (&f.password, String::new()),
        ] {
            field.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        f.remember = connection.as_ref().is_some_and(|c| c.remember_password);
        f.had_saved_password = f.remember;
        f.share_clipboard = connection.as_ref().is_some_and(|c| c.share_clipboard);
        f.error = None;
        let placeholder = if f.had_saved_password {
            "Leave blank to use the keyring or ask at sign-in"
        } else {
            "Asked for when connecting"
        };
        f.password
            .update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
        self.mode = Mode::Edit(connection.map(|c| c.id));
        self.notice = None;
        // The first field, so Tab walks the form top to bottom.
        self.form.host.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn value(field: &Entity<InputState>, cx: &App) -> String {
        field.read(cx).value().trim().to_string()
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Mode::Edit(id) = self.mode.clone() else {
            return;
        };
        let f = &self.form;
        let host = Self::value(&f.host, cx);
        let host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        let port_text = Self::value(&f.port, cx);
        let port = if port_text.is_empty() {
            Some(DEFAULT_PORT)
        } else {
            port_text.parse::<u16>().ok().filter(|p| *p > 0)
        };
        let error = if host.is_empty() {
            Some("Enter the server's host name or address.")
        } else if host.contains(char::is_whitespace) {
            Some("The host can't contain spaces.")
        } else if port.is_none() {
            Some("The port is a number from 1 to 65535.")
        } else {
            None
        };
        if let Some(error) = error {
            self.form.error = Some(error.into());
            cx.notify();
            return;
        }
        let name = Self::value(&f.name, cx);
        let username = Self::value(&f.username, cx);
        let password = f.password.read(cx).value().to_string();
        let mut connection = match id
            .as_ref()
            .and_then(|id| self.connections.read(cx).get(id).cloned())
        {
            Some(c) => c,
            None => Connection::new("", "", DEFAULT_PORT),
        };
        connection.name = if name.is_empty() || name == connection.host && name == connection.name {
            host.clone()
        } else {
            name
        };
        connection.share_clipboard = f.share_clipboard;
        let obsolete = connection.edit_login(
            host,
            port.unwrap_or(DEFAULT_PORT),
            (!username.is_empty()).then_some(username),
            f.remember,
        );
        let verify = f.remember && !password.is_empty();
        if !self
            .connections
            .update(cx, |c, cx| c.upsert(connection.clone(), cx))
        {
            return;
        }
        if let Some(account) = obsolete {
            with_secrets(cx, move |s| {
                if let Err(e) = s.delete(&account) {
                    log::warn!("deleting saved password: {e}");
                }
            })
            .detach();
        }

        let id = connection.id.clone();
        let name = connection.name.clone();
        self.selected = Some(id);
        self.mode = Mode::Browse;
        self.form
            .password
            .update(cx, |s, cx| s.set_value("", window, cx));
        if verify {
            cx.emit(LauncherEvent::Connect(connection, Login::Entered(password)));
        }
        if self.notice.as_ref().is_none_or(|n| !n.error) {
            self.notice = Some(Notice {
                text: format!("Saved {name}.").into(),
                error: false,
            });
        }
        window.focus(&self.focus, cx);
        if let Some(i) = self.selected_index(cx) {
            self.list_scroll.scroll_to_item(i);
        }
        cx.notify();
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_shortcuts {
            self.show_shortcuts = false;
        } else if self.mode != Mode::Browse {
            self.mode = Mode::Browse;
            self.form
                .password
                .update(cx, |s, cx| s.set_value("", window, cx));
            window.focus(&self.focus, cx);
        } else {
            self.notice = None;
        }
        cx.notify();
    }

    fn delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<Self>) {
        if !self.browsing() {
            return;
        }
        if let Some(id) = self.selected.clone() {
            self.mode = Mode::ConfirmDelete(id);
            self.notice = None;
            cx.notify();
        }
    }

    fn delete_now(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.selected_index(cx).unwrap_or(0);
        let Some(removed) = self.connections.update(cx, |c, cx| c.remove(&id, cx)) else {
            return;
        };
        let account = removed.account().to_owned();
        with_secrets(cx, move |s| {
            if let Err(e) = s.delete(&account) {
                log::warn!("deleting saved password: {e}");
            }
        })
        .detach();
        self.mode = Mode::Browse;
        let len = self.list(cx).len();
        self.selected = None;
        if len > 0 {
            self.select_index(index.min(len - 1), cx);
        }
        self.notice = Some(Notice {
            text: format!("Deleted {}.", removed.name).into(),
            error: false,
        });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn toggle_shortcuts(&mut self, _: &ToggleShortcuts, _: &mut Window, cx: &mut Context<Self>) {
        self.show_shortcuts = !self.show_shortcuts;
        cx.notify();
    }

    fn quit(&mut self, _: &Quit, _: &mut Window, cx: &mut Context<Self>) {
        cx.quit();
    }
}

impl Focusable for Launcher {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

// ---------------------------------------------------------------- rendering

impl Launcher {
    fn render_sidebar(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = &look.palette;
        let list = self.list(cx).to_vec();
        let count = list.len();
        let rows = list.into_iter().enumerate().map(|(ix, c)| {
            let selected = self.selected.as_deref() == Some(c.id.as_str());
            let editing = matches!(&self.mode, Mode::Edit(Some(id)) if *id == c.id);
            div()
                .id(("connection", ix))
                .relative()
                .px(px(22.0))
                .py(px(10.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .cursor_pointer()
                .when(selected, |d| {
                    d.bg(look.c(p.selection))
                        .child(ui::accent_bar(look.c(p.accent)))
                })
                .when(!selected, |d| {
                    d.hover(|s| s.bg(with_alpha(look.c(p.selection), 0.5)))
                })
                .child(
                    div()
                        .text_color(look.c(if selected {
                            p.bright_foreground
                        } else {
                            p.foreground
                        }))
                        .when(selected, |d| d.font_weight(FontWeight::MEDIUM))
                        .truncate()
                        .child(format!(
                            "{}{}",
                            if c.name == c.host && c.port != DEFAULT_PORT {
                                c.address()
                            } else {
                                c.name.clone()
                            },
                            if editing { "  (editing)" } else { "" }
                        )),
                )
                .when(c.name != c.host, |d| {
                    d.child(
                        div()
                            .text_color(look.c(p.dark_foreground))
                            .text_size(look.text_scaled(0.92))
                            .truncate()
                            .child(c.address()),
                    )
                })
                .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                    if this.mode != Mode::Browse && !matches!(this.mode, Mode::ConfirmDelete(_)) {
                        return;
                    }
                    this.mode = Mode::Browse;
                    this.select_index(ix, cx);
                    window.focus(&this.focus, cx);
                    if e.click_count() >= 2 {
                        this.connect(cx);
                    }
                }))
        });

        div()
            .flex_none()
            .w(px(246.0))
            .h_full()
            .flex()
            .flex_col()
            .bg(look.surface(p.dark_background))
            .border_r_1()
            .border_color(look.c(p.selection))
            .child(
                div()
                    .px(px(22.0))
                    .pt(px(24.0))
                    .pb(px(18.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .size(px(9.0))
                            .bg(look.c(p.accent))
                            .rounded(look.radius_sm()),
                    )
                    .child(
                        div()
                            .text_size(look.text_scaled(1.2))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(look.c(p.bright_foreground))
                            .child("omavnc"),
                    ),
            )
            .child(
                div()
                    .px(px(22.0))
                    .pb(px(8.0))
                    .flex()
                    .flex_row()
                    .justify_between()
                    .child(ui::eyebrow("Connections", look))
                    .when(count > 0, |d| d.child(ui::eyebrow(count.to_string(), look))),
            )
            .child(
                div()
                    .id("connection-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.list_scroll)
                    .children(rows),
            )
            .child(
                div()
                    .p(px(14.0))
                    .border_t_1()
                    .border_color(look.c(p.selection))
                    .child(
                        div()
                            .id("new-connection")
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(look.radius_sm())
                            .cursor_pointer()
                            .text_color(look.c(p.foreground))
                            .hover(|s| s.bg(look.c(p.selection)))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(8.0))
                                    .child(div().text_color(look.c(p.accent)).child("+"))
                                    .child("New connection"),
                            )
                            .child(ui::kbd("Ctrl+N", look))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.show_shortcuts = false;
                                this.start_edit(None, window, cx);
                            })),
                    ),
            )
    }

    fn render_empty(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = &look.palette;
        // A small monitor, drawn rather than an icon font.
        let monitor = div()
            .flex()
            .flex_col()
            .items_center()
            .child(
                div()
                    .w(px(76.0))
                    .h(px(50.0))
                    .border_2()
                    .border_color(look.c(p.muted))
                    .rounded(look.radius_sm())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(div().w(px(18.0)).h(px(2.0)).bg(look.c(p.accent))),
            )
            .child(div().w(px(4.0)).h(px(9.0)).bg(look.c(p.muted)))
            .child(div().w(px(30.0)).h(px(2.0)).bg(look.c(p.muted)));
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(14.0))
            .child(monitor)
            .child(
                div()
                    .pt(px(10.0))
                    .text_size(look.text_scaled(1.45))
                    .text_color(look.c(p.bright_foreground))
                    .child("No saved connections"),
            )
            .child(
                div()
                    .text_color(look.c(p.dark_foreground))
                    .child("Add a VNC server to get started."),
            )
            .child(
                div()
                    .pt(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        Button::new("empty-new")
                            .primary()
                            .label("New connection")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.start_edit(None, window, cx)
                            })),
                    )
                    .child(ui::kbd("Ctrl+N", look)),
            )
    }

    fn detail_row(label: &str, value: impl IntoElement, look: &Look) -> gpui::Div {
        div()
            .flex()
            .flex_row()
            .items_center()
            .py(px(9.0))
            .border_b_1()
            .border_color(with_alpha(look.c(look.palette.selection), 0.7))
            .child(
                div()
                    .w(px(112.0))
                    .flex_none()
                    .text_color(look.c(look.palette.dark_foreground))
                    .child(label.to_string()),
            )
            .child(div().flex_1().min_w_0().child(value))
    }

    fn render_details(
        &self,
        c: &Connection,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = &look.palette;
        let named = c.name != c.host;
        let title = c.name.clone();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(26.0))
            .w_full()
            .max_w(px(560.0))
            .mx_auto()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(7.0))
                    .child(ui::eyebrow("Remote desktop", look))
                    .child(
                        div()
                            .text_size(look.text_scaled(2.0))
                            .line_height(look.text_scaled(2.5))
                            .text_color(look.c(p.bright_foreground))
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .text_color(look.c(p.dark_foreground))
                            .truncate()
                            .child(if named {
                                c.address()
                            } else {
                                format!("VNC · Port {}", c.port)
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .border_t_1()
                    .border_color(look.c(p.selection))
                    .child(Self::detail_row(
                        "Username",
                        div().truncate().child(
                            c.username
                                .clone()
                                .unwrap_or_else(|| "Ask if required".into()),
                        ),
                        look,
                    ))
                    .child(Self::detail_row(
                        "Password",
                        div().child(if c.remember_password {
                            "Use keyring"
                        } else {
                            "Ask at sign-in"
                        }),
                        look,
                    ))
                    .child(Self::detail_row(
                        "Clipboard",
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .size(px(6.0))
                                    .rounded_full()
                                    .bg(look.c(if c.share_clipboard { p.green } else { p.muted })),
                            )
                            .child(if c.share_clipboard {
                                "Shared both ways"
                            } else {
                                "Off"
                            }),
                        look,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        Button::new("connect")
                            .primary()
                            .large()
                            .w(px(112.0))
                            .h(px(34.0))
                            .label("Connect")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.connect(cx))),
                    )
                    .child(
                        Button::new("edit")
                            .outline()
                            .label("Edit")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                if let Some(c) = this.selected_connection(cx) {
                                    this.start_edit(Some(c), window, cx);
                                }
                            })),
                    )
                    .child(ui::spacer())
                    .child(
                        Button::new("delete")
                            .ghost()
                            .label("Delete")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.delete(&Delete, window, cx)
                            })),
                    ),
            )
    }

    fn field(label: &str, input: &Entity<InputState>, look: &Look) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap(px(7.0))
            .child(ui::eyebrow(label.to_string(), look))
            .child(Input::new(input))
    }

    fn render_editor(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = &look.palette;
        let f = &self.form;
        let verify = f.remember && !f.password.read(cx).value().is_empty();
        let title = if self.mode == Mode::Edit(None) {
            "New connection"
        } else {
            "Edit connection"
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(16.0))
            .w_full()
            .max_w(px(540.0))
            .mx_auto()
            .child(
                div()
                    .pb(px(6.0))
                    .text_size(look.text_scaled(1.6))
                    .text_color(look.c(p.bright_foreground))
                    .child(title),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(12.0))
                    .child(Self::field("Host", &f.host, look).flex_1())
                    .child(Self::field("Port", &f.port, look).w(px(110.0))),
            )
            .child(Self::field("Name", &f.name, look))
            .child(Self::field("Username", &f.username, look))
            .child(
                Switch::new("share-clipboard")
                    .checked(f.share_clipboard)
                    .label("Share clipboard both ways")
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.form.share_clipboard = *checked;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .pt(px(4.0))
                    .child(
                        Switch::new("remember")
                            .checked(f.remember)
                            .label("Remember password")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.form.remember = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_color(look.c(p.dark_foreground))
                            .text_size(look.text_scaled(0.92))
                            .child(if f.remember {
                                "New passwords go into the keyring after a successful sign-in."
                            } else if f.had_saved_password {
                                "The saved password will be removed from the keyring."
                            } else {
                                "You'll be asked for it each time you connect."
                            }),
                    ),
            )
            .when(f.remember, |d| {
                d.child(Self::field("Password", &f.password, look))
            })
            .when_some(f.error.clone(), |d, e| d.child(ui::error_text(e, look)))
            .child(
                div()
                    .pt(px(6.0))
                    .flex()
                    .flex_row()
                    .gap(px(10.0))
                    .child(
                        Button::new("save")
                            .primary()
                            .label(if verify { "Save & connect" } else { "Save" })
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.save(window, cx)
                            })),
                    )
                    .child(
                        Button::new("cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.cancel(&Cancel, window, cx)
                            })),
                    ),
            )
    }

    fn render_confirm_delete(
        &self,
        id: &str,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = &look.palette;
        let name = self
            .connections
            .read(cx)
            .get(id)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .max_w(px(520.0))
            .child(
                div()
                    .text_size(look.text_scaled(1.6))
                    .text_color(look.c(p.bright_foreground))
                    .child(format!("Delete {name}?")),
            )
            .child(div().text_color(look.c(p.dark_foreground)).child(
                "This removes the connection and forgets its saved password. It can't be undone.",
            ))
            .child(
                div()
                    .pt(px(8.0))
                    .flex()
                    .flex_row()
                    .gap(px(10.0))
                    .child(
                        Button::new("confirm-delete")
                            .danger()
                            .label("Delete")
                            .on_click(cx.listener({
                                let id = id.to_string();
                                move |this, _: &ClickEvent, window, cx| {
                                    this.delete_now(id.clone(), window, cx)
                                }
                            })),
                    )
                    .child(
                        Button::new("cancel-delete")
                            .ghost()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.cancel(&Cancel, window, cx)
                            })),
                    ),
            )
    }

    fn render_footer(&self, look: &Look, compact: bool) -> impl IntoElement + use<> {
        let p = &look.palette;
        let has_items = self.selected.is_some();
        let hints: Vec<(&[&str], &str)> = match self.mode {
            Mode::Edit(_) => vec![
                (&["Enter"], "Save"),
                (&["Esc"], "Cancel"),
                (&["Tab"], "Next field"),
            ],
            Mode::ConfirmDelete(_) => vec![(&["Enter"], "Delete"), (&["Esc"], "Keep it")],
            Mode::Browse if has_items && compact => vec![
                (&["↑", "↓"], "Select"),
                (&["Enter"], "Connect"),
                (&["Ctrl+E"], "Edit"),
            ],
            Mode::Browse if has_items => vec![
                (&["↑", "↓"], "Select"),
                (&["Enter"], "Connect"),
                (&["Ctrl+N"], "New"),
                (&["Ctrl+E"], "Edit"),
                (&["Del"], "Delete"),
            ],
            Mode::Browse => vec![(&["Ctrl+N"], "New connection"), (&["Ctrl+Q"], "Quit")],
        };
        div()
            .flex_none()
            .h(px(38.0))
            .px(px(22.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(20.0))
            .border_t_1()
            .border_color(look.c(p.selection))
            .bg(look.surface(p.dark_background))
            .text_size(look.text_scaled(0.92))
            .children(
                hints
                    .into_iter()
                    .map(|(keys, label)| ui::hint(keys, label, look)),
            )
            .child(ui::spacer())
            .child(ui::hint(&["F1"], "Shortcuts", look))
    }
}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = Look::get(cx).clone();
        let p = &look.palette;
        let empty = self.list(cx).is_empty();

        let main: gpui::AnyElement = match self.mode.clone() {
            Mode::Edit(_) => self.render_editor(&look, cx).into_any_element(),
            Mode::ConfirmDelete(id) => self
                .render_confirm_delete(&id, &look, cx)
                .into_any_element(),
            Mode::Browse => match self.selected_connection(cx) {
                Some(c) if !empty => self.render_details(&c, &look, cx).into_any_element(),
                _ => self.render_empty(&look, cx).into_any_element(),
            },
        };
        let notice = self.notice.as_ref().map(|n| {
            if n.error {
                ui::error_text(n.text.clone(), &look)
            } else {
                div()
                    .text_color(look.c(p.dark_foreground))
                    .child(n.text.clone())
            }
        });

        div()
            .id("launcher")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::select_prev))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::on_connect))
            .on_action(cx.listener(Self::new_connection))
            .on_action(cx.listener(Self::edit_or_save))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::toggle_shortcuts))
            .on_action(cx.listener(Self::quit))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .text_color(look.c(p.foreground))
            .font_family(look.font.clone())
            .text_size(look.text())
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(self.render_sidebar(&look, cx))
                    .child(
                        div()
                            .id("main")
                            .bg(look.surface(p.background))
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .px(px(34.0))
                            .py(px(34.0))
                            .gap(px(24.0))
                            .when(self.mode == Mode::Browse && !empty, |d| {
                                d.child(ui::spacer())
                            })
                            .child(main)
                            .children(notice.filter(|_| {
                                !(empty
                                    && self.mode == Mode::Browse
                                    && self.notice.as_ref().is_some_and(|n| !n.error))
                            }))
                            .when(self.mode == Mode::Browse && !empty, |d| {
                                d.child(ui::spacer())
                            }),
                    ),
            )
            .child(self.render_footer(&look, f32::from(window.viewport_size().width) < 760.0))
            .when(self.show_shortcuts, |d| {
                d.child(
                    ui::scrim(&look)
                        .id("shortcuts")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.show_shortcuts = false;
                            cx.notify();
                        }))
                        .child(ui::shortcuts_card(&look)),
                )
            })
    }
}
