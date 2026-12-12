//! omavnc: a VNC viewer for Omarchy.

mod app;
mod geometry;
mod keymap;
mod launcher;
mod palette;
mod paths;
mod remote;
mod secrets;
mod store;
mod theme;
mod ui;
mod viewer;

use std::{collections::HashMap, sync::Arc};

use gpui::{App, AppContext, CursorHideMode, QuitMode};

use crate::{
    app::{AppState, Connections},
    paths::Paths,
    remote::DemoAuth,
    secrets::{Keyring, MemorySecrets, SecretStore},
    store::{Connection, Store},
};

const USAGE: &str = "\
Usage: omavnc [--demo[=password|userpass]]

  (no options)          Open the connection launcher.
  --demo                Open a viewer on a built-in demo desktop, no server needed.
  --demo=password       The same, but the demo asks for a password (it's \"demo\").
  --demo=userpass       The same, asking for a username and password.
";

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("omavnc=info"))
        .init();

    let mut demo = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--demo" => demo = Some(DemoAuth::None),
            "--demo=password" => demo = Some(DemoAuth::Password),
            "--demo=userpass" => demo = Some(DemoAuth::UsernameAndPassword),
            "-h" | "--help" => {
                print!("{USAGE}");
                return;
            }
            other => {
                eprint!("omavnc: unknown option {other}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    gpui_platform::application()
        .with_assets(gpui_kit_assets::Assets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            gpui_component::init(cx);
            // GPUI hides the pointer while typing by default; a VNC viewer
            // must never lose its pointer.
            cx.set_cursor_hide_mode(CursorHideMode::Never);

            let paths = Paths::from_env();
            theme::init(&paths, cx);
            launcher::bind_keys(cx);
            viewer::bind_keys(cx);

            let (secrets, connections): (Arc<dyn SecretStore>, _) = match demo {
                // The demo never touches the keyring or the connections file.
                Some(_) => (
                    Arc::new(MemorySecrets::default()),
                    cx.new(|_| Connections {
                        store: Store::empty(std::env::temp_dir().join("omavnc-demo-unused.toml")),
                        load_error: None,
                    }),
                ),
                None => (Arc::new(Keyring), Connections::load(&paths, cx)),
            };
            cx.set_global(AppState {
                secrets,
                connections,
                demo,
                viewers: HashMap::new(),
            });

            match demo {
                Some(_) => {
                    let mut c = Connection::new("Demo", "demo.invalid", 5900);
                    c.id = "demo".into();
                    viewer::open(c, None, cx);
                }
                None => launcher::open(cx),
            }
            cx.activate(true);
        });
}
