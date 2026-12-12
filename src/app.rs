//! App-wide state: the saved connections and the keyring.

use std::sync::Arc;

use gpui::{App, AppContext, Context, Entity, EventEmitter, Global};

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

    fn save(&mut self, cx: &mut Context<Self>) -> bool {
        // Don't overwrite a file we couldn't parse with an empty list.
        if self.load_error.is_some() {
            cx.emit(ConnectionsEvent::SaveFailed(
                "Not saving: fix or move the unreadable connections file first.".into(),
            ));
            return false;
        }
        if let Err(e) = self.store.save() {
            log::error!("saving connections: {e}");
            cx.emit(ConnectionsEvent::SaveFailed(format!(
                "Couldn't save your connections: {e}"
            )));
            return false;
        }
        cx.notify();
        true
    }

    // Only allow keyring changes once the profile change is durable.
    pub fn upsert(&mut self, connection: Connection, cx: &mut Context<Self>) -> bool {
        let before = self.store.connections.clone();
        self.store.upsert(connection);
        if !self.save(cx) {
            self.store.connections = before;
            return false;
        }
        true
    }

    pub fn remove(&mut self, id: &str, cx: &mut Context<Self>) -> Option<Connection> {
        let before = self.store.connections.clone();
        let removed = self.store.remove(id)?;
        if !self.save(cx) {
            self.store.connections = before;
            return None;
        }
        Some(removed)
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
