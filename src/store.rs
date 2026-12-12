//! Saved connections: `connections.toml`, written atomically. Passwords never
//! go in this file; they live in the keyring (see `secrets`).

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 5900;

fn default_port() -> u16 {
    DEFAULT_PORT
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    /// Stable profile identity. Older profiles also use it as the keyring account.
    pub id: String,
    pub name: String,
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default)]
    pub remember_password: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credential_id: Option<String>,
    // Profiles created before the switch was added already shared text.
    #[serde(default = "legacy_clipboard")]
    pub share_clipboard: bool,
}

fn legacy_clipboard() -> bool {
    true
}

impl Connection {
    pub fn account(&self) -> &str {
        self.credential_id.as_deref().unwrap_or(&self.id)
    }

    /// Rotate the account independently of deletion. Even a locked keyring
    /// or a delayed write can never supply the old secret to the new host.
    pub fn edit_login(
        &mut self,
        host: String,
        port: u16,
        username: Option<String>,
        remember: bool,
    ) -> Option<String> {
        let changed = !self.host.eq_ignore_ascii_case(&host)
            || self.port != port
            || self.username != username;
        let obsolete = if self.remember_password && (changed || !remember) {
            let old = self.account().to_owned();
            self.credential_id = Some(new_id());
            Some(old)
        } else {
            None
        };
        self.host = host;
        self.port = port;
        self.username = username;
        self.remember_password = remember;
        obsolete
    }

    pub fn new(name: impl Into<String>, host: impl Into<String>, port: u16) -> Self {
        Self {
            id: new_id(),
            name: name.into(),
            host: host.into(),
            port,
            username: None,
            remember_password: false,
            credential_id: None,
            share_clipboard: false,
        }
    }

    /// `host:port`, with IPv6 literals bracketed.
    pub fn address(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default, rename = "connection")]
    connections: Vec<Connection>,
}

/// A random 128-bit hex id. `RandomState` is seeded from the OS, so this
/// needs no extra crate.
pub fn new_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::with_capacity(32);
    for salt in 0..2u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(salt);
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default(),
        );
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

#[derive(Debug)]
pub struct Store {
    path: PathBuf,
    pub connections: Vec<Connection>,
}

impl Store {
    /// An empty store that saves to `path`.
    pub fn empty(path: PathBuf) -> Self {
        Self {
            path,
            connections: Vec::new(),
        }
    }

    /// Loads `path`. When it doesn't exist yet (first run), imports the hosts
    /// from TigerVNC's history and saves them, so the user's hosts are there.
    pub fn load_or_import(path: PathBuf, tigervnc_history: &Path) -> io::Result<Self> {
        match fs::read_to_string(&path) {
            Ok(text) => {
                let file: File = toml::from_str(&text).map_err(|e| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{}: {e}", path.display()),
                    )
                })?;
                Ok(Self {
                    path,
                    connections: file.connections,
                })
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut store = Self::empty(path);
                store.connections = import_tigervnc_history(tigervnc_history);
                if !store.connections.is_empty() {
                    store.save()?;
                }
                Ok(store)
            }
            Err(e) => Err(e),
        }
    }

    pub fn get(&self, id: &str) -> Option<&Connection> {
        self.connections.iter().find(|c| c.id == id)
    }

    /// Inserts or replaces by id.
    pub fn upsert(&mut self, connection: Connection) {
        match self.connections.iter_mut().find(|c| c.id == connection.id) {
            Some(existing) => *existing = connection,
            None => self.connections.push(connection),
        }
    }

    pub fn remove(&mut self, id: &str) -> Option<Connection> {
        let index = self.connections.iter().position(|c| c.id == id)?;
        Some(self.connections.remove(index))
    }

    /// Writes the file atomically: a temp file in the same directory, synced,
    /// then renamed over the old one. Readable by the owner only.
    pub fn save(&self) -> io::Result<()> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let text = toml::to_string_pretty(&File {
            connections: self.connections.clone(),
        })
        .map_err(|e| io::Error::other(e.to_string()))?;
        let tmp = dir.join(format!(
            ".{}.{}.tmp",
            self.path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("connections.toml"),
            std::process::id()
        ));
        let result = (|| {
            let mut file = {
                use std::os::unix::fs::OpenOptionsExt;
                fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&tmp)?
            };
            file.write_all(
                b"# omavnc connections. Passwords are kept in the keyring, never here.\n\n",
            )?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&tmp, &self.path)?;
            // Make the rename itself durable.
            if let Ok(d) = fs::File::open(dir) {
                let _ = d.sync_all();
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}

/// Parses TigerVNC's `host[:display|::port]` syntax. A single-colon number
/// below 100 is a display offset from 5900, anything else is a port; IPv6
/// literals come in brackets.
pub fn parse_vnc_address(text: &str) -> Option<(String, u16)> {
    let text = text.trim();
    if text.is_empty() || text.starts_with('#') {
        return None;
    }
    let (host, rest) = if let Some(after) = text.strip_prefix('[') {
        let end = after.find(']')?;
        (after[..end].to_string(), &after[end + 1..])
    } else if text.matches(':').count() > 2 {
        // A bare IPv6 address without a port.
        return Some((text.to_string(), DEFAULT_PORT));
    } else {
        match text.find(':') {
            Some(i) => (text[..i].to_string(), &text[i..]),
            None => (text.to_string(), ""),
        }
    };
    if host.is_empty() || host.contains(char::is_whitespace) {
        return None;
    }
    let port = if let Some(port) = rest.strip_prefix("::") {
        port.parse().ok()?
    } else if let Some(n) = rest.strip_prefix(':') {
        let n: u32 = n.parse().ok()?;
        let port = if n < 100 { 5900 + n } else { n };
        u16::try_from(port).ok()?
    } else if rest.is_empty() {
        DEFAULT_PORT
    } else {
        return None;
    };
    Some((host, port))
}

/// One connection per distinct host in TigerVNC's history, most recent first
/// (TigerVNC writes the newest entry at the top).
pub fn import_tigervnc_history(path: &Path) -> Vec<Connection> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out: Vec<Connection> = Vec::new();
    for line in text.lines() {
        if let Some((host, port)) = parse_vnc_address(line)
            && !out.iter().any(|c| c.host == host && c.port == port)
        {
            out.push(Connection::new(host.clone(), host, port));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::{MemorySecrets, SecretStore};

    #[test]
    fn round_trip_keeps_everything_but_passwords() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("omavnc/connections.toml");
        let secrets = MemorySecrets::default();

        let mut store = Store::empty(path.clone());
        let mut a = Connection::new("Office", "office.example", 5901);
        a.username = Some("maanav".into());
        a.remember_password = true;
        secrets.set(&a.id, "hunter2-very-secret").unwrap();
        let b = Connection::new("Lab", "fe80::1", 5900);
        store.upsert(a.clone());
        store.upsert(b.clone());
        store.save().unwrap();

        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("hunter2"), "password leaked into {text}");
        assert!(
            !text.lines().any(|l| l.trim_start().starts_with("password")),
            "no password key: {text}"
        );

        let loaded = Store::load_or_import(path.clone(), &dir.path().join("none")).unwrap();
        assert_eq!(loaded.connections, vec![a.clone(), b]);
        assert_eq!(
            secrets.get(&a.id).unwrap().as_deref(),
            Some("hunter2-very-secret")
        );

        // No temp files left behind, and the file is private.
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("connections.toml")]);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn upsert_replaces_and_remove_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::empty(dir.path().join("c.toml"));
        let mut a = Connection::new("A", "a", 5900);
        store.upsert(a.clone());
        a.name = "A2".into();
        store.upsert(a.clone());
        assert_eq!(store.connections.len(), 1);
        assert_eq!(store.get(&a.id).unwrap().name, "A2");
        assert!(store.remove(&a.id).is_some());
        assert!(store.connections.is_empty());
    }

    #[test]
    fn missing_port_defaults_to_5900() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        fs::write(
            &path,
            "[[connection]]\nid = \"x\"\nname = \"n\"\nhost = \"h\"\n",
        )
        .unwrap();
        let store = Store::load_or_import(path, Path::new("/nonexistent")).unwrap();
        assert_eq!(store.connections[0].port, 5900);
        assert!(!store.connections[0].remember_password);
        assert!(store.connections[0].share_clipboard);
        assert!(!Connection::new("test", "h", 5900).share_clipboard);
    }

    #[test]
    fn profile_edits_isolate_keyring_accounts() {
        let mut c = Connection::new("work", "host", 5900);
        c.remember_password = true;
        let id = c.id.clone();
        assert_eq!(c.edit_login("HOST".into(), 5900, None, true), None);
        assert_eq!(c.account(), id);
        for (host, port, user, remember) in [
            ("new", 5900, None, true),
            ("new", 5901, None, true),
            ("new", 5901, Some("other".into()), true),
            ("new", 5901, Some("other".into()), false),
        ] {
            let old = c.account().to_owned();
            assert_eq!(
                c.edit_login(host.into(), port, user, remember).as_ref(),
                Some(&old)
            );
            assert_ne!(c.account(), old);
            assert_eq!(c.id, id);
        }
    }

    #[test]
    fn ids_are_unique() {
        let ids: std::collections::HashSet<_> = (0..100).map(|_| new_id()).collect();
        assert_eq!(ids.len(), 100);
    }

    #[test]
    fn parses_tigervnc_addresses() {
        assert_eq!(
            parse_vnc_address("192.0.2.10:5900"),
            Some(("192.0.2.10".into(), 5900))
        );
        assert_eq!(parse_vnc_address("host:1"), Some(("host".into(), 5901)));
        assert_eq!(parse_vnc_address("host::5"), Some(("host".into(), 5)));
        assert_eq!(parse_vnc_address("host"), Some(("host".into(), 5900)));
        assert_eq!(parse_vnc_address("[::1]:5902"), Some(("::1".into(), 5902)));
        assert_eq!(
            parse_vnc_address("2001:db8::1"),
            Some(("2001:db8::1".into(), 5900))
        );
        // TigerVNC reads a double colon as a port, so this is host "fe80", port 1.
        assert_eq!(parse_vnc_address("fe80::1"), Some(("fe80".into(), 1)));
        assert_eq!(parse_vnc_address("  "), None);
        assert_eq!(parse_vnc_address("host:notaport"), None);
        assert_eq!(parse_vnc_address("host:99999"), None);
    }

    #[test]
    fn first_run_imports_tigervnc_history() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("tigervnc.history");
        fs::write(&history, "192.0.2.10:5900\nbox:1\n\n192.0.2.10:5900\n").unwrap();
        let path = dir.path().join("cfg/omavnc/connections.toml");

        let store = Store::load_or_import(path.clone(), &history).unwrap();
        let hosts: Vec<_> = store
            .connections
            .iter()
            .map(|c| (c.host.as_str(), c.port))
            .collect();
        assert_eq!(hosts, vec![("192.0.2.10", 5900), ("box", 5901)]);
        assert_eq!(store.connections[0].name, "192.0.2.10");
        assert!(path.exists(), "import is saved");

        // Second run reads the file and doesn't import again.
        fs::write(&history, "other:5900\n").unwrap();
        let again = Store::load_or_import(path, &history).unwrap();
        assert_eq!(again.connections, store.connections);
    }

    #[test]
    fn no_history_means_empty_and_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.toml");
        let store = Store::load_or_import(path.clone(), &dir.path().join("missing")).unwrap();
        assert!(store.connections.is_empty());
        assert!(!path.exists());
    }
}
