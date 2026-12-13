# Omavnc

A VNC viewer for Linux that remembers your logins, never loses the pointer, and follows your Omarchy theme. Built in Rust with [GPUI](https://gpui.rs).

![Omavnc launcher showing three sample connections over a blurred amber wallpaper](docs/launcher.png)

- **Saved connections.** Host, port and username live in `~/.config/omavnc/connections.toml`; passwords go in your keyring (Secret Service), never in the file.
- **Clipboard sharing.** Enable two-way text sync per connection. Omavnc negotiates UTF-8 with servers that support Extended Clipboard.
- **Automatic reconnect.** If an established session loses its network connection, Omavnc retries up to eight times. Press Enter to retry immediately or Esc to return to the launcher.
- **Connection stats.** Press F8, then I to toggle the overlay. It shows TCP round-trip time, screen updates drawn per second, incoming bandwidth and the most recent rectangle encoding. A still desktop can show zero FPS.
- **A pointer that stays put.** The remote cursor is drawn locally at your pointer, with no lag, and the system pointer comes back whenever there's no remote one to draw.
- **Fits your desktop.** Colors follow the Omarchy theme live, and corners follow Hyprland's rounding. The launcher and viewer margins follow Foot's background opacity and blur. The remote desktop stays opaque.
- **Fast on real networks.** Tight (with JPEG) and ZRLE encodings, CopyRect, and resizing the remote desktop to the window.
- Logs in with Apple Diffie-Hellman (username and password, as wayvnc offers it), classic VNC passwords, or no auth.

### Background transparency

Omavnc watches `~/.config/foot/foot.ini` and the standard Omarchy theme include. It uses `alpha` and `blur` from Foot's startup color section, normally `[colors-dark]`. Setting `alpha=0.85` gives the background 85% opacity. With `blur=yes`, Omavnc asks the compositor to blur the area behind it. If no alpha is configured, the window remains opaque.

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

![Omavnc viewer with the toolbar open and translucent margins around the opaque demo desktop](docs/viewer.png)

| Viewer | |
|---|---|
| F8 | Toolbar (or move the pointer to the top edge) |
| Esc | Close the toolbar |
| *With the toolbar open:* | |
| I | Toggle connection stats |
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

## Saved logins and clipboard

Select a profile and press **Ctrl+E** to edit it. Entering a new password changes Save to **Save & connect**. The password goes into the keyring only after the server accepts it. A failed login keeps the previous password for that login. Editing the host, port or username separates the new login from the old keyring entry.

**Share clipboard both ways** is off for new connections, including unsaved command-line addresses. Profiles from earlier versions keep sharing enabled. When enabled, Omavnc syncs the current text on connection and when returning to the viewer. Only enable this for servers you trust. Servers without Extended Clipboard support use Latin-1, which replaces unsupported characters with `?`.

Use a trusted network or encrypted tunnel such as a VPN. The supported VNC authentication methods do not encrypt the desktop session.

## Layout

- `crates/rfb` is the RFB protocol client: handshake, auth, decoders, input. Its tests run mock servers and a real TigerVNC `Xvnc`.
- `src/` is the app: the launcher, the viewer, the theme, the connection store and the keyring.

## License

MIT
