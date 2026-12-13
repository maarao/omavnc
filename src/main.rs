//! omavnc: a VNC viewer for Omarchy.

mod app;
mod foot;
mod geometry;
mod keymap;
mod launcher;
mod palette;
mod paths;
mod remote;
mod secrets;
mod shell;
mod store;
mod theme;
mod ui;
mod viewer;

use std::sync::Arc;

use gpui::{App, AppContext, CursorHideMode, QuitMode};

use crate::{
    app::{AppState, Connections},
    paths::Paths,
    remote::DemoAuth,
    secrets::{Keyring, MemorySecrets, SecretStore},
    store::{Connection, Store},
};

const USAGE: &str = "\
Usage: omavnc [HOST[:DISPLAY|::PORT]]
       omavnc --demo[=password|userpass]

  (no options)          Open the connection launcher.
  HOST[:DISPLAY|::PORT] Connect straight away, as TigerVNC's viewer does
                        (HOST:1 is port 5901, HOST::5999 is port 5999). A saved
                        connection to the same host and port is used, with its
                        remembered password.
  --demo                Open a viewer on a built-in demo desktop, no server needed.
  --demo=password       The same, but the demo asks for a password (it's \"demo\").
  --demo=userpass       The same, asking for a username and password.
";

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("omavnc=info"))
        .init();

    let mut demo = None;
    let mut address = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--demo" => demo = Some(DemoAuth::None),
            "--demo=password" => demo = Some(DemoAuth::Password),
            "--demo=userpass" => demo = Some(DemoAuth::UsernameAndPassword),
            "-h" | "--help" => {
                print!("{USAGE}");
                return;
            }
            other if !other.starts_with('-') && address.is_none() => {
                let Some(parsed) = store::parse_vnc_address(other) else {
                    eprint!("omavnc: can't read the address {other}\n\n{USAGE}");
                    std::process::exit(2);
                };
                address = Some(parsed);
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
            });

            match demo {
                Some(_) => {
                    let mut c = Connection::new("Demo", "demo.invalid", 5900);
                    c.id = "demo".into();
                    shell::open(Some(c), cx);
                }
                None => {
                    let start = address.map(|(host, port)| {
                        let saved = AppState::get(cx)
                            .connections
                            .read(cx)
                            .list()
                            .iter()
                            .find(|c| c.host.eq_ignore_ascii_case(&host) && c.port == port);
                        saved
                            .cloned()
                            .unwrap_or_else(|| Connection::new(host.clone(), host, port))
                    });
                    shell::open(start, cx)
                }
            }
            cx.activate(true);
        });
}
