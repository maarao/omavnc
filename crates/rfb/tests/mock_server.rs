//! Handshake and session tests against in-process mock RFB servers.

mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::JoinHandle;
use std::time::Duration;

use aes::Aes128;
use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use common::{disconnect_error, next};
use md5::{Digest, Md5};
use num_bigint::BigUint;
use rfb::{Config, CredentialKind, Error, Event};

/// RFC 2409 Oakley group 2 (1024-bit MODP).
const PRIME: &str = "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7EDEE386BFB5A899FA5AE9F24117C4B1FE649286651ECE65381FFFFFFFFFFFFFFFF";

struct Peer(TcpStream);

impl Peer {
    fn read(&mut self, n: usize) -> Vec<u8> {
        let mut b = vec![0; n];
        self.0.read_exact(&mut b).expect("server read");
        b
    }
    fn u8(&mut self) -> u8 {
        self.read(1)[0]
    }
    fn write(&mut self, b: &[u8]) {
        self.0.write_all(b).expect("server write");
    }
    fn u32_out(&mut self, v: u32) {
        self.write(&v.to_be_bytes());
    }
    fn string_out(&mut self, s: &[u8]) {
        self.u32_out(s.len() as u32);
        self.write(s);
    }
    /// Block until the client hangs up.
    fn expect_eof(&mut self) {
        let mut b = [0u8; 64];
        loop {
            match self.0.read(&mut b) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    }

    /// 3.8 version exchange and security-type offer; returns the client's pick.
    fn greet_38(&mut self, types: &[u8]) -> u8 {
        self.write(b"RFB 003.008\n");
        assert_eq!(self.read(12), b"RFB 003.008\n");
        self.write(&[types.len() as u8]);
        self.write(types);
        self.u8()
    }

    fn server_init(&mut self, w: u16, h: u16, name: &str, expect_shared: bool) {
        assert_eq!(self.u8(), expect_shared as u8, "ClientInit shared flag");
        self.write(&w.to_be_bytes());
        self.write(&h.to_be_bytes());
        // Server's native format: 32bpp BGRX, the client overrides it anyway.
        self.write(&[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]);
        self.string_out(name.as_bytes());
    }

    /// SetPixelFormat, SetEncodings, then the first update request.
    fn client_setup(&mut self, w: u16, h: u16) {
        let spf = self.read(20);
        assert_eq!(&spf[..4], &[0, 0, 0, 0]);
        assert_eq!(
            &spf[4..],
            &[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]
        );
        let head = self.read(4);
        assert_eq!(&head[..2], &[2, 0]);
        let n = u16::from_be_bytes([head[2], head[3]]) as usize;
        let encs: Vec<i32> = self
            .read(4 * n)
            .chunks(4)
            .map(|c| i32::from_be_bytes(c.try_into().unwrap()))
            .collect();
        assert_eq!(
            encs,
            vec![
                7,
                16,
                1,
                0,
                -239,
                -223,
                -308,
                -224,
                -250,
                -24,
                0xc0a1e5ceu32 as i32
            ]
        );
        self.expect_request(false, w, h);
    }

    fn expect_request(&mut self, incremental: bool, w: u16, h: u16) {
        let mut want = vec![3, incremental as u8, 0, 0, 0, 0];
        want.extend_from_slice(&w.to_be_bytes());
        want.extend_from_slice(&h.to_be_bytes());
        assert_eq!(self.read(10), want, "FramebufferUpdateRequest");
    }

    /// Run the Apple DH exchange; returns the username and password the
    /// client sent.
    fn apple_dh(&mut self) -> (String, String) {
        let prime = BigUint::parse_bytes(PRIME.as_bytes(), 16).unwrap();
        let key_len = 128;
        let mut private = [0u8; 128];
        getrandom::fill(&mut private).unwrap();
        let private = BigUint::from_bytes_be(&private) % &prime;
        let public = BigUint::from(2u32).modpow(&private, &prime);
        self.write(&2u16.to_be_bytes());
        self.write(&(key_len as u16).to_be_bytes());
        self.write(&pad(&prime, key_len));
        self.write(&pad(&public, key_len));

        let mut creds = self.read(128);
        let client_public = BigUint::from_bytes_be(&self.read(key_len));
        assert!(client_public > BigUint::from(1u32) && client_public < prime);
        let shared = client_public.modpow(&private, &prime);
        let key = Md5::digest(pad(&shared, key_len));
        let aes = Aes128::new_from_slice(&key).unwrap();
        for block in creds.as_chunks_mut::<16>().0 {
            aes.decrypt_block(block.into());
        }
        (cstr(&creds[..64]), cstr(&creds[64..]))
    }

    /// Run VNC auth; true if the client's response matches `password`.
    fn vnc_auth(&mut self, password: &str) -> bool {
        let mut challenge = [0u8; 16];
        getrandom::fill(&mut challenge).unwrap();
        self.write(&challenge);
        let resp = self.read(16);
        // Independent reference: DES-ECB keyed with the bit-reversed password.
        let mut key = [0u8; 8];
        for (k, b) in key.iter_mut().zip(password.as_bytes()) {
            *k = b.reverse_bits();
        }
        let des = des::Des::new(&key.into());
        let mut want = challenge;
        for block in want.as_chunks_mut::<8>().0 {
            des.encrypt_block(block.into());
        }
        resp == want
    }
}

fn pad(n: &BigUint, len: usize) -> Vec<u8> {
    let b = n.to_bytes_be();
    let mut v = vec![0; len - b.len()];
    v.extend_from_slice(&b);
    v
}

fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).expect("NUL terminator");
    String::from_utf8(b[..end].to_vec()).unwrap()
}

/// Accept one connection on a fresh port and run `f` with it.
fn serve(f: impl FnOnce(&mut Peer) + Send + 'static) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let (s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        f(&mut Peer(s));
    });
    (port, handle)
}

fn config(port: u16, user: Option<&str>, pass: Option<&str>) -> Config {
    Config {
        host: "127.0.0.1".into(),
        port,
        username: user.map(Into::into),
        password: pass.map(Into::into),
        shared: true,
        ..Default::default()
    }
}

fn expect_connected(rx: &async_channel::Receiver<Event>, w: u32, h: u32) {
    match next(rx) {
        Event::Connected { width, height, .. } => assert_eq!((width, height), (w, h)),
        e => panic!("expected Connected, got {e:?}"),
    }
}

#[test]
fn apple_dh_full_exchange() {
    let (port, server) = serve(|p| {
        assert_eq!(p.greet_38(&[129, 5, 30, 2]), 30);
        let (user, pass) = p.apple_dh();
        assert_eq!(
            (user.as_str(), pass.as_str()),
            ("maanav", "hunter2 ünïcode")
        );
        p.u32_out(0);
        p.server_init(32, 16, "wayvnc", true);
        p.client_setup(32, 16);
        p.expect_eof();
    });
    let (session, rx) = rfb::connect(config(port, Some("maanav"), Some("hunter2 ünïcode")));
    match next(&rx) {
        Event::Connected {
            name,
            width,
            height,
        } => assert_eq!((name.as_str(), width, height), ("wayvnc", 32, 16)),
        e => panic!("{e:?}"),
    }
    let fb = session.framebuffer();
    assert_eq!(fb.lock().unwrap().pixels.len(), 32 * 16);
    session.close();
    assert!(disconnect_error(&rx).is_none());
    server.join().unwrap();
}

#[test]
fn apple_dh_wrong_password() {
    let (port, server) = serve(|p| {
        assert_eq!(p.greet_38(&[30]), 30);
        let (user, pass) = p.apple_dh();
        assert_eq!(user, "maanav");
        assert_ne!(pass, "right");
        p.u32_out(1);
        p.string_out(b"Authentication failed");
    });
    let (_session, rx) = rfb::connect(config(port, Some("maanav"), Some("wrong")));
    match disconnect_error(&rx) {
        Some(Error::AuthFailed(reason)) => assert_eq!(reason, "Authentication failed"),
        e => panic!("{e:?}"),
    }
    server.join().unwrap();
}

#[test]
fn vnc_auth_success_and_failure() {
    for (pass, ok) in [("s3cret-long-password", true), ("nope", false)] {
        let (port, server) = serve(move |p| {
            assert_eq!(p.greet_38(&[30, 2]), 2);
            if p.vnc_auth("s3cret-long-password") {
                p.u32_out(0);
                p.server_init(8, 8, "x", true);
                p.client_setup(8, 8);
                p.expect_eof();
            } else {
                p.u32_out(1);
                p.string_out(b"bad password");
            }
        });
        // Password only, so VNC auth even though type 30 is offered first.
        let (session, rx) = rfb::connect(config(port, None, Some(pass)));
        if ok {
            expect_connected(&rx, 8, 8);
            assert!(session.authenticated());
            session.close();
            assert!(disconnect_error(&rx).is_none());
        } else {
            match disconnect_error(&rx) {
                Some(Error::AuthFailed(reason)) => assert_eq!(reason, "bad password"),
                e => panic!("{e:?}"),
            }
        }
        server.join().unwrap();
    }
}

#[test]
fn rfb_33_vnc_auth() {
    let (port, server) = serve(|p| {
        p.write(b"RFB 003.003\n");
        assert_eq!(p.read(12), b"RFB 003.003\n");
        p.u32_out(2);
        assert!(p.vnc_auth("password"));
        p.u32_out(0);
        p.server_init(10, 5, "old", false);
        p.client_setup(10, 5);
        p.expect_eof();
    });
    let mut cfg = config(port, None, Some("password"));
    cfg.shared = false;
    let (session, rx) = rfb::connect(cfg);
    expect_connected(&rx, 10, 5);
    session.close();
    assert!(disconnect_error(&rx).is_none());
    server.join().unwrap();
}

#[test]
fn rfb_33_failure_has_no_reason() {
    let (port, server) = serve(|p| {
        p.write(b"RFB 003.003\n");
        p.read(12);
        p.u32_out(2);
        assert!(!p.vnc_auth("other"));
        p.u32_out(1);
    });
    let (_session, rx) = rfb::connect(config(port, None, Some("password")));
    assert!(matches!(disconnect_error(&rx), Some(Error::AuthFailed(r)) if r.is_empty()));
    server.join().unwrap();
}

#[test]
fn rfb_33_none_and_37_none_skip_security_result() {
    // 3.3 with None: straight to ClientInit.
    let (port, server) = serve(|p| {
        p.write(b"RFB 003.003\n");
        p.read(12);
        p.u32_out(1);
        p.server_init(2, 2, "n", true);
        p.client_setup(2, 2);
        p.expect_eof();
    });
    let (session, rx) = rfb::connect(config(port, None, None));
    expect_connected(&rx, 2, 2);
    session.close();
    server.join().unwrap();

    // 3.7 with None: also no SecurityResult.
    let (port, server) = serve(|p| {
        p.write(b"RFB 003.007\n");
        assert_eq!(p.read(12), b"RFB 003.007\n");
        p.write(&[1, 1]);
        assert_eq!(p.u8(), 1);
        p.server_init(3, 3, "n", true);
        p.client_setup(3, 3);
        p.expect_eof();
    });
    let (session, rx) = rfb::connect(config(port, None, None));
    expect_connected(&rx, 3, 3);
    session.close();
    server.join().unwrap();
}

#[test]
fn credentials_required() {
    for (types, kind) in [
        (vec![129u8, 5, 30, 2], CredentialKind::UsernameAndPassword),
        (vec![30], CredentialKind::UsernameAndPassword),
        (vec![2], CredentialKind::Password),
    ] {
        let offered = types.clone();
        let (port, server) = serve(move |p| {
            p.write(b"RFB 003.008\n");
            p.read(12);
            p.write(&[offered.len() as u8]);
            p.write(&offered);
            p.expect_eof();
        });
        let (_session, rx) = rfb::connect(config(port, None, None));
        match disconnect_error(&rx) {
            Some(Error::CredentialsRequired(k)) => assert_eq!(k, kind, "{types:?}"),
            e => panic!("{e:?}"),
        }
        server.join().unwrap();
    }

    // 3.3, server insists on VNC auth.
    let (port, server) = serve(|p| {
        p.write(b"RFB 003.003\n");
        p.read(12);
        p.u32_out(2);
        p.expect_eof();
    });
    let (_session, rx) = rfb::connect(config(port, None, None));
    assert!(matches!(
        disconnect_error(&rx),
        Some(Error::CredentialsRequired(CredentialKind::Password))
    ));
    server.join().unwrap();
}

#[test]
fn unsupported_security() {
    let (port, server) = serve(|p| {
        p.write(b"RFB 003.008\n");
        p.read(12);
        p.write(&[2, 5, 129]);
        p.expect_eof();
    });
    let (_session, rx) = rfb::connect(config(port, Some("u"), Some("p")));
    match disconnect_error(&rx) {
        Some(Error::UnsupportedSecurity(t)) => assert_eq!(t, vec![5, 129]),
        e => panic!("{e:?}"),
    }
    server.join().unwrap();
}

#[test]
fn server_refusal_and_garbage() {
    let (port, server) = serve(|p| {
        p.write(b"RFB 003.008\n");
        p.read(12);
        p.write(&[0]);
        p.string_out(b"Too many security failures");
    });
    let (_session, rx) = rfb::connect(config(port, None, None));
    assert!(
        matches!(disconnect_error(&rx), Some(Error::Protocol(m)) if m.contains("Too many security failures"))
    );
    server.join().unwrap();

    let (port, server) = serve(|p| p.write(b"HTTP/1.1 200\n"));
    let (_session, rx) = rfb::connect(config(port, None, None));
    assert!(matches!(disconnect_error(&rx), Some(Error::Protocol(_))));
    server.join().unwrap();
}

#[test]
fn connect_refused() {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (_session, rx) = rfb::connect(config(port, None, None));
    assert!(matches!(disconnect_error(&rx), Some(Error::Connect(_))));
}

fn rect_header(p: &mut Peer, x: u16, y: u16, w: u16, h: u16, enc: i32) {
    for v in [x, y, w, h] {
        p.write(&v.to_be_bytes());
    }
    p.write(&enc.to_be_bytes());
}

#[test]
fn full_session() {
    let (port, server) = serve(|p| {
        assert_eq!(p.greet_38(&[1]), 1);
        p.u32_out(0);
        p.server_init(4, 2, "mock", true);
        p.client_setup(4, 2);

        // Update: raw, Tight fill, cursor.
        p.write(&[0, 0, 0, 3]);
        rect_header(p, 0, 0, 2, 1, 0);
        p.write(&[0x30, 0x20, 0x10, 0, 0x03, 0x02, 0x01, 0]);
        rect_header(p, 2, 0, 2, 2, 7);
        p.write(&[0x80, 0xaa, 0xbb, 0xcc]);
        rect_header(p, 1, 0, 2, 1, -239);
        p.write(&[1, 2, 3, 0, 4, 5, 6, 0, 0b0100_0000]);
        // Bell and ServerCutText (Latin-1).
        p.write(&[2]);
        p.write(&[3, 0, 0, 0]);
        p.string_out(b"h\xe9llo");
        p.expect_request(true, 4, 2);

        // Input from the client.
        assert_eq!(p.read(6), vec![5, 1, 0, 3, 0, 1]);
        assert_eq!(p.read(8), vec![4, 1, 0, 0, 0, 0, 0, 0x61]);
        assert_eq!(p.read(10), vec![6, 0, 0, 0, 0, 0, 0, 2, b'a', b'?']);

        // ExtendedDesktopSize to 8x4 with one screen.
        p.write(&[0, 0, 0, 1]);
        rect_header(p, 0, 0, 8, 4, -308);
        p.write(&[1, 0, 0, 0]);
        p.u32_out(0x1234);
        p.write(&[0, 0, 0, 0, 0, 8, 0, 4]);
        p.u32_out(7);
        p.expect_request(false, 8, 4);

        // The client's SetDesktopSize keeps the screen id and flags.
        let mut want = vec![251, 0, 0, 16, 0, 8, 1, 0];
        want.extend_from_slice(&0x1234u32.to_be_bytes());
        want.extend_from_slice(&[0, 0, 0, 0, 0, 16, 0, 8]);
        want.extend_from_slice(&7u32.to_be_bytes());
        assert_eq!(p.read(want.len()), want);

        // A refused resize (status 3) changes nothing; then DesktopSize with
        // LastRect ending a 0xFFFF-rect update, and a colour map to ignore.
        p.write(&[0, 0, 0, 1]);
        rect_header(p, 1, 3, 16, 8, -308);
        p.write(&[0, 0, 0, 0]);
        p.expect_request(true, 8, 4);
        p.write(&[0, 0, 0xff, 0xff]);
        rect_header(p, 0, 0, 6, 3, -223);
        rect_header(p, 0, 0, 0, 0, -224);
        p.expect_request(false, 6, 3);
        p.write(&[1, 0, 0, 0, 0, 1, 1, 2, 3, 4, 5, 6]);
        p.write(&[2]);
        p.expect_eof();
    });

    let (session, rx) = rfb::connect(config(port, None, None));
    assert!(!session.can_resize());
    session.request_resize(100, 100); // unsupported yet: ignored
    match next(&rx) {
        Event::Connected {
            name,
            width,
            height,
        } => assert_eq!((name.as_str(), width, height), ("mock", 4, 2)),
        e => panic!("{e:?}"),
    }
    match next(&rx) {
        Event::CursorChanged(c) => {
            assert_eq!((c.width, c.height, c.hotspot_x, c.hotspot_y), (2, 1, 1, 0));
            assert_eq!(c.rgba, vec![0, 0, 0, 0, 6, 5, 4, 255]);
        }
        e => panic!("{e:?}"),
    }
    assert!(matches!(next(&rx), Event::FrameUpdated));
    {
        let fb = session.framebuffer();
        let fb = fb.lock().unwrap();
        assert_eq!(
            fb.pixels,
            vec![
                0xFF102030, 0xFF010203, 0xFFAABBCC, 0xFFAABBCC, 0xFF000000, 0xFF000000, 0xFFAABBCC,
                0xFFAABBCC
            ]
        );
        assert!(fb.generation >= 2);
    }
    assert!(matches!(next(&rx), Event::Bell));
    assert!(matches!(next(&rx), Event::Clipboard(t) if t == "héllo"));

    session.pointer(3, 1, rfb::buttons::LEFT);
    session.key(rfb::char_keysym('a'), true);
    session.clipboard("a€");

    assert!(matches!(
        next(&rx),
        Event::Resized {
            width: 8,
            height: 4
        }
    ));
    assert!(matches!(next(&rx), Event::FrameUpdated));
    assert!(session.can_resize());
    assert_eq!(session.framebuffer().lock().unwrap().pixels.len(), 32);
    session.request_resize(16, 8);

    // The refused resize only produces FrameUpdated; the DesktopSize update's
    // FrameUpdated may be coalesced into it if we haven't consumed it yet.
    let mut rest = Vec::new();
    loop {
        let ev = next(&rx);
        let bell = matches!(ev, Event::Bell);
        rest.push(ev);
        if bell {
            break;
        }
    }
    assert!(matches!(rest[0], Event::FrameUpdated), "{rest:?}");
    assert!(
        matches!(
            rest[1],
            Event::Resized {
                width: 6,
                height: 3
            }
        ),
        "{rest:?}"
    );
    assert!(
        rest.len() == 3 || (rest.len() == 4 && matches!(rest[2], Event::FrameUpdated)),
        "{rest:?}"
    );
    assert_eq!(session.framebuffer().lock().unwrap().width, 6);

    session.close();
    session.close();
    assert!(disconnect_error(&rx).is_none());
    session.pointer(0, 0, 0); // ignored after the end
    server.join().unwrap();
}

#[test]
fn server_hangup_is_an_error() {
    let (port, server) = serve(|p| {
        assert_eq!(p.greet_38(&[1]), 1);
        p.u32_out(0);
        p.server_init(1, 1, "bye", true);
        p.client_setup(1, 1);
    });
    let (_session, rx) = rfb::connect(config(port, None, None));
    expect_connected(&rx, 1, 1);
    assert!(matches!(disconnect_error(&rx), Some(Error::Io(_))));
    server.join().unwrap();
}

#[test]
fn close_while_connecting() {
    // A listener that never answers: close() must still end the session.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (session, rx) = rfb::connect(config(port, None, None));
    std::thread::sleep(Duration::from_millis(100));
    session.close();
    assert!(disconnect_error(&rx).is_none());
}

fn clipboard_peer(p: &mut Peer) {
    assert_eq!(p.greet_38(&[1]), 1);
    p.u32_out(0);
    p.server_init(1, 1, "clipboard", true);
    p.client_setup(1, 1);
    // Caps, zero unsolicited bytes, all plain text actions.
    p.write(&[3, 0, 0, 0, 255, 255, 255, 248, 31, 0, 0, 1, 0, 0, 0, 0]);
}

#[test]
fn extended_clipboard_in_both_directions() {
    use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
    let (port, server) = serve(|p| {
        clipboard_peer(p);
        assert_eq!(
            p.read(16),
            [6, 0, 0, 0, 255, 255, 255, 248, 31, 0, 0, 1, 0, 0, 0, 0]
        );
        p.write(&[2]); // tell the test client that negotiation is complete
        assert_eq!(p.read(12), [6, 0, 0, 0, 255, 255, 255, 252, 8, 0, 0, 1]);
        p.write(&[3, 0, 0, 0, 255, 255, 255, 252, 2, 0, 0, 1]);
        assert_eq!(p.read(4), [6, 0, 0, 0]);
        let size = i32::from_be_bytes(p.read(4).try_into().unwrap());
        assert!(size < -4);
        assert_eq!(p.read(4), [16, 0, 0, 1]);
        let mut raw = Vec::new();
        ZlibDecoder::new(p.read((-size - 4) as usize).as_slice())
            .read_to_end(&mut raw)
            .unwrap();
        let expected = "→\r\n🐧\0".as_bytes();
        assert_eq!(&raw[..4], &(expected.len() as u32).to_be_bytes());
        assert_eq!(&raw[4..], expected);

        p.write(&[3, 0, 0, 0, 255, 255, 255, 252, 8, 0, 0, 1]);
        assert_eq!(p.read(12), [6, 0, 0, 0, 255, 255, 255, 252, 2, 0, 0, 1]);
        let text = "東京\r\n🎉\0".as_bytes();
        let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
        z.write_all(&(text.len() as u32).to_be_bytes()).unwrap();
        z.write_all(text).unwrap();
        let payload = z.finish().unwrap();
        p.write(&[3, 0, 0, 0]);
        p.write(&(-(payload.len() as i32 + 4)).to_be_bytes());
        p.write(&[16, 0, 0, 1]);
        p.write(&payload);
        p.expect_eof();
    });
    let (session, rx) = rfb::connect(config(port, None, None));
    expect_connected(&rx, 1, 1);
    assert!(!session.authenticated());
    assert!(matches!(next(&rx), Event::Bell));
    session.clipboard("→\n🐧");
    assert!(matches!(next(&rx), Event::Clipboard(s) if s == "東京\n🎉"));
    session.close();
    server.join().unwrap();
}

#[test]
fn disabled_clipboard_ignores_classic_and_extended_messages() {
    let (port, server) = serve(|p| {
        clipboard_peer(p);
        p.write(&[3, 0, 0, 0]);
        p.string_out(b"remote");
        p.write(&[3, 0, 0, 0, 255, 255, 255, 252, 8, 0, 0, 1]);
        p.write(&[2]);
        // No caps, request or local clipboard data should precede the key.
        assert_eq!(p.read(8), [4, 1, 0, 0, 0, 0, 0, 97]);
    });
    let mut cfg = config(port, None, None);
    cfg.disable_clipboard = true;
    let (session, rx) = rfb::connect(cfg);
    expect_connected(&rx, 1, 1);
    assert!(matches!(next(&rx), Event::Bell));
    session.clipboard("private");
    session.key(97, true);
    server.join().unwrap();
}
