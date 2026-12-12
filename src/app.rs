//! App-wide state: the saved connections, the keyring, and open viewers.

use std::{collections::HashMap, sync::Arc};

use gpui::{AnyWindowHandle, App, AppContext, Context, Entity, EventEmitter, Global};

use crate::{
    paths::Paths,
    remote::DemoAuth,
    secrets::SecretStore,
    store::{Connection, Store},
};

pub struct AppState {
    pub secrets: Arc<dyn SecretStore>,
    pub connections: Entity<Connections>,
    /// `--demo`: connections go to the built-in demo server.
    pub demo: Option<DemoAuth>,
    /// Open viewer windows by connection id, so connecting twice focuses
    /// the window already there.
    pub viewers: HashMap<String, AnyWindowHandle>,
}

impl Global for AppState {}

impl AppState {
    pub fn get(cx: &App) -> &AppState {
        cx.global::<AppState>()
    }

    pub fn secrets(cx: &App) -> Arc<dyn SecretStore> {
        cx.global::<AppState>().secrets.clone()
    }
}

/// Saved connections, observed by the launcher.
pub struct Connections {
    pub store: Store,
    /// Why the file couldn't be read, if it couldn't.
    pub load_error: Option<String>,
}

pub enum ConnectionsEvent {
    SaveFailed(String),
}

impl EventEmitter<ConnectionsEvent> for Connections {}

impl Connections {
    pub fn load(paths: &Paths, cx: &mut App) -> Entity<Self> {
        let (store, load_error) =
            match Store::load_or_import(paths.connections_file(), &paths.tigervnc_history) {
                Ok(store) => (store, None),
                Err(e) => {
                    log::error!("loading connections: {e}");
                    (
                        Store::empty(paths.connections_file()),
                        Some(format!("Couldn't read your saved connections: {e}")),
                    )
                }
            };
        cx.new(|_| Self { store, load_error })
    }

    pub fn list(&self) -> &[Connection] {
        &self.store.connections
    }

    pub fn get(&self, id: &str) -> Option<&Connection> {
        self.store.get(id)
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        // Don't overwrite a file we couldn't parse with an empty list.
        if self.load_error.is_some() {
            cx.emit(ConnectionsEvent::SaveFailed(
                "Not saving: fix or move the unreadable connections file first.".into(),
            ));
            return;
        }
        if let Err(e) = self.store.save() {
            log::error!("saving connections: {e}");
            cx.emit(ConnectionsEvent::SaveFailed(format!(
                "Couldn't save your connections: {e}"
            )));
        }
        cx.notify();
    }

    pub fn upsert(&mut self, connection: Connection, cx: &mut Context<Self>) {
        self.store.upsert(connection);
        self.save(cx);
    }

    pub fn remove(&mut self, id: &str, cx: &mut Context<Self>) -> Option<Connection> {
        let removed = self.store.remove(id);
        self.save(cx);
        removed
    }
}

/// Runs a keyring call off the UI thread.
pub fn with_secrets<R: Send + 'static>(
    cx: &App,
    f: impl FnOnce(&dyn SecretStore) -> R + Send + 'static,
) -> gpui::Task<R> {
    let secrets = AppState::secrets(cx);
    cx.background_spawn(async move { f(secrets.as_ref()) })
}
