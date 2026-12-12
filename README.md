# Omavnc

A VNC viewer for Linux that remembers your logins, never loses the pointer, and follows your Omarchy theme. Built in Rust with [GPUI](https://gpui.rs).

![The viewer with its toolbar open](docs/viewer.png)

- **Saved connections.** Host, port and username live in `~/.config/omavnc/connections.toml`; passwords go in your keyring (Secret Service), never in the file.
- **A pointer that stays put.** The remote cursor is drawn locally at your pointer, with no lag, and the system pointer comes back whenever there's no remote one to draw.
- **Fits your desktop.** Colors follow the Omarchy theme live, light or dark; corners follow Hyprland's rounding.
- **Fast on real networks.** Tight (with JPEG) and ZRLE encodings, CopyRect, and resizing the remote desktop to the window.
- Logs in with Apple Diffie-Hellman (username and password, as wayvnc offers it), classic VNC passwords, or no auth.

## Shortcuts

| Launcher | |
|---|---|
| Up / Down | Select a connection |
| Enter | Connect (or save, while editing) |
| Ctrl+N | New connection |
| Ctrl+E | Edit connection |
| Delete | Delete connection |
| Esc | Cancel editing |
| F1 | Show shortcuts |
| Ctrl+Q | Quit |

| Viewer | |
|---|---|
| F8 | Toolbar (or move the pointer to the top edge) |
| Esc | Close the toolbar |
| *With the toolbar open:* | |
| S | Fit / 1:1 |
| R | Resize remote to window |
| C | Send Ctrl+Alt+Del |
| F | Full screen |
| D | Disconnect |

Everything else, while the viewer has focus, goes to the remote desktop.

## Build

```sh
cargo build --release
install -Dm755 target/release/omavnc ~/.local/bin/omavnc
install -Dm644 share/omavnc.desktop ~/.local/share/applications/omavnc.desktop
install -Dm644 share/omavnc.svg ~/.local/share/icons/hicolor/scalable/apps/omavnc.svg
```

`omavnc host:1` or `omavnc host::5901` connects straight away, as TigerVNC's viewer does, using a saved connection's remembered password when the host and port match one. `omavnc --demo` opens a viewer on a built-in animated desktop, no server needed.

The clipboard syncs both ways. The classic VNC clipboard carries Latin-1 only, so characters outside it (arrows, emoji, CJK) arrive as `?`.

## Layout

- `crates/rfb` is the RFB protocol client: handshake, auth, decoders, input. Its tests run mock servers and a real TigerVNC `Xvnc`.
- `src/` is the app: the launcher, the viewer, the theme, the connection store and the keyring.

## License

MIT
