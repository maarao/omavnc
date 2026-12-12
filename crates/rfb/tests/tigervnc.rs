//! Against a real TigerVNC server (Xvnc). Fails, rather than skips, when
//! Xvnc isn't installed.

mod common;

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{disconnect_error, next, next_within};
use rfb::{Config, Error, Event};

const PASSWORD: &str = "omavnc-test";

/// Kills Xvnc and removes the temp dir, even when the test panics.
struct Server {
    child: Child,
    dir: PathBuf,
    display: u32,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn free_display() -> u32 {
    (40..200)
        .find(|n| {
            !PathBuf::from(format!("/tmp/.X{n}-lock")).exists()
                && !PathBuf::from(format!("/tmp/.X11-unix/X{n}")).exists()
        })
        .expect("no free X display")
}

fn start_xvnc() -> Server {
    let dir = std::env::temp_dir().join(format!("omavnc-rfb-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let passwd_file = dir.join("passwd");

    let mut vncpasswd = Command::new("/usr/bin/vncpasswd")
        .arg("-f")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("vncpasswd must be installed");
    vncpasswd
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{PASSWORD}\n{PASSWORD}\n").as_bytes())
        .unwrap();
    let out = vncpasswd.wait_with_output().unwrap();
    assert!(
        out.status.success() && !out.stdout.is_empty(),
        "vncpasswd -f failed"
    );
    std::fs::write(&passwd_file, &out.stdout).unwrap();

    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let display = free_display();
    let child = Command::new("/usr/bin/Xvnc")
        .arg(format!(":{display}"))
        .args(["-rfbport", &port.to_string()])
        .args(["-SecurityTypes", "VncAuth"])
        .arg("-PasswordFile")
        .arg(&passwd_file)
        .args([
            "-geometry",
            "640x480",
            "-depth",
            "24",
            "-localhost",
            "-nolisten",
            "tcp",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("Xvnc must be installed at /usr/bin/Xvnc");
    let mut server = Server {
        child,
        dir,
        display,
        port,
    };

    let deadline = Instant::now() + Duration::from_secs(15);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        if let Some(status) = server.child.try_wait().unwrap() {
            panic!("Xvnc exited early: {status}");
        }
        assert!(Instant::now() < deadline, "Xvnc didn't start listening");
        std::thread::sleep(Duration::from_millis(50));
    }
    server
}

fn config(port: u16, password: &str) -> Config {
    Config {
        host: "127.0.0.1".into(),
        port,
        password: Some(password.into()),
        shared: true,
        ..Default::default()
    }
}

/// Drain events until `pred` holds, failing after `timeout`.
fn wait_until(
    rx: &async_channel::Receiver<Event>,
    timeout: Duration,
    mut pred: impl FnMut(&Event) -> bool,
) -> Vec<Event> {
    let deadline = Instant::now() + timeout;
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Some(ev) = next_within(rx, left) else {
            panic!("condition not met; events: {seen:?}");
        };
        if let Event::Disconnected(e) = &ev {
            panic!("disconnected: {e:?}");
        }
        let done = pred(&ev);
        seen.push(ev);
        if done {
            return seen;
        }
    }
}

#[test]
fn tigervnc_session() {
    let server = start_xvnc();

    // Wrong password first: one failure is well under TigerVNC's blacklist threshold.
    let (_s, rx) = rfb::connect(config(server.port, "wrong-password"));
    match disconnect_error(&rx) {
        Some(Error::AuthFailed(_)) => {}
        e => panic!("expected AuthFailed, got {e:?}"),
    }

    let (session, rx) = rfb::connect(config(server.port, PASSWORD));
    match next(&rx) {
        Event::Connected {
            width,
            height,
            name,
        } => {
            assert_eq!((width, height), (640, 480));
            assert!(!name.is_empty());
        }
        e => panic!("expected Connected, got {e:?}"),
    }
    wait_until(&rx, Duration::from_secs(10), |e| {
        matches!(e, Event::FrameUpdated)
    });
    assert!(session.authenticated());
    let stats = session.statistics();
    assert!(stats.received > 0);
    assert!(stats.encoding.is_some());
    #[cfg(target_os = "linux")]
    assert!(stats.rtt.is_some());
    let fb = session.framebuffer();
    {
        let fb = fb.lock().unwrap();
        assert_eq!((fb.width, fb.height), (640, 480));
        assert_eq!(fb.pixels.len(), 640 * 480);
        assert!(fb.pixels.iter().all(|p| p >> 24 == 0xFF));
    }
    assert!(
        session.can_resize(),
        "TigerVNC supports ExtendedDesktopSize"
    );

    // Paint the root window and watch the pixels change.
    let status = Command::new("/usr/bin/xsetroot")
        .args(["-solid", "#3366cc"])
        .env("DISPLAY", format!(":{}", server.display))
        .status()
        .expect("run xsetroot");
    assert!(status.success());
    let target = 0xFF3366CC;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (centre, corner) = {
            let fb = fb.lock().unwrap();
            (fb.pixels[240 * 640 + 320], fb.pixels[0])
        };
        if centre == target && corner == target {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "root colour never arrived: centre {centre:08x} corner {corner:08x}"
        );
        let _ = next_within(&rx, Duration::from_millis(200));
    }

    // Exercise input paths (no observable effect needed, just no breakage).
    session.pointer(10, 10, 0);
    session.key(rfb::keysym::SHIFT_L, true);
    session.key(rfb::keysym::SHIFT_L, false);
    session.clipboard("hello from omavnc");

    // Resize via SetDesktopSize.
    session.request_resize(800, 600);
    wait_until(&rx, Duration::from_secs(10), |e| {
        matches!(
            e,
            Event::Resized {
                width: 800,
                height: 600
            }
        )
    });
    {
        let fb = fb.lock().unwrap();
        assert_eq!(
            (fb.width, fb.height, fb.pixels.len()),
            (800, 600, 800 * 600)
        );
    }
    // The new area gets repainted with the root colour.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let p = fb.lock().unwrap().pixels[599 * 800 + 799];
        if p == target {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "resized area never painted: {p:08x}"
        );
        let _ = next_within(&rx, Duration::from_millis(200));
    }

    session.close();
    assert!(disconnect_error(&rx).is_none());
    drop(server);
}
