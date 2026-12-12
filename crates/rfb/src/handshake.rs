//! Version exchange, security negotiation and authentication, ClientInit and
//! ServerInit.

use std::io::{Read, Write};

use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};
use des::Des;
use md5::{Digest, Md5};
use num_bigint::BigUint;

use crate::proto::{Ctx, ReadExt};
use crate::{Config, CredentialKind, Error};

pub(crate) const SEC_NONE: u8 = 1;
pub(crate) const SEC_VNC: u8 = 2;
pub(crate) const SEC_APPLE_DH: u8 = 30;

/// Largest Diffie-Hellman key we accept (bytes); wayvnc and macOS use 256.
const MAX_DH_KEY_LEN: usize = 1024;

pub(crate) struct ServerInit {
    pub authenticated: bool,
    pub width: u16,
    pub height: u16,
    pub name: String,
}

/// Run the handshake up to and including ServerInit.
pub(crate) fn handshake<R: Read, W: Write>(
    r: &mut R,
    w: &mut W,
    config: &Config,
) -> Result<ServerInit, Error> {
    let minor = negotiate_version(r, w)?;
    let sec = negotiate_security(r, w, config, minor)?;
    match sec {
        SEC_NONE => {}
        SEC_VNC => vnc_auth(r, w, config.password.as_deref().unwrap_or_default())?,
        SEC_APPLE_DH => apple_dh_auth(
            r,
            w,
            config.username.as_deref().unwrap_or_default(),
            config.password.as_deref().unwrap_or_default(),
        )?,
        _ => unreachable!("negotiate_security only returns supported types"),
    }
    // 3.8 always sends SecurityResult; older versions skip it for None.
    if minor >= 8 || sec != SEC_NONE {
        security_result(r, minor)?;
    }

    w.write_all(&[config.shared as u8]).ctx()?;
    w.flush().ctx()?;

    let width = r.read_u16().ctx()?;
    let height = r.read_u16().ctx()?;
    let _pixel_format: [u8; 16] = r.read_fixed().ctx()?;
    let name_len = r.read_u32().ctx()? as usize;
    let name = String::from_utf8_lossy(&r.read_vec(name_len).ctx()?).into_owned();
    Ok(ServerInit {
        authenticated: sec != SEC_NONE,
        width,
        height,
        name,
    })
}

/// Exchange ProtocolVersion; returns the minor version we speak (3, 7 or 8).
fn negotiate_version<R: Read, W: Write>(r: &mut R, w: &mut W) -> Result<u32, Error> {
    let v: [u8; 12] = r.read_fixed().ctx()?;
    let bad = || {
        Error::Protocol(format!(
            "not an RFB server (greeting {:?})",
            String::from_utf8_lossy(&v)
        ))
    };
    if &v[..4] != b"RFB " || v[7] != b'.' || v[11] != b'\n' {
        return Err(bad());
    }
    let num = |s: &[u8]| {
        std::str::from_utf8(s)
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
    };
    let (major, minor) = (
        num(&v[4..7]).ok_or_else(bad)?,
        num(&v[8..11]).ok_or_else(bad)?,
    );
    let ours = match (major, minor) {
        (0..3, _) => {
            return Err(Error::Protocol(format!(
                "unsupported RFB version {major}.{minor}"
            )));
        }
        (3, 0..7) => 3,
        (3, 7) => 7,
        // 3.8, Apple's 3.889, and anything newer speak 3.8.
        _ => 8,
    };
    w.write_all(format!("RFB 003.{ours:03}\n").as_bytes())
        .ctx()?;
    w.flush().ctx()?;
    Ok(ours)
}

fn negotiate_security<R: Read, W: Write>(
    r: &mut R,
    w: &mut W,
    config: &Config,
    minor: u32,
) -> Result<u8, Error> {
    if minor < 7 {
        // 3.3: the server decides.
        let t = r.read_u32().ctx()?;
        if t == 0 {
            return Err(refused(r));
        }
        let Ok(t8) = u8::try_from(t) else {
            return Err(Error::Protocol(format!("invalid security type {t}")));
        };
        // Same rules as for a one-element offer.
        return choose_security(&[t8], config);
    }

    let n = r.read_u8().ctx()?;
    if n == 0 {
        return Err(refused(r));
    }
    let types = r.read_vec(n as usize).ctx()?;
    let chosen = choose_security(&types, config)?;
    w.write_all(&[chosen]).ctx()?;
    w.flush().ctx()?;
    Ok(chosen)
}

/// The server refused the connection before authentication; it sends a reason.
fn refused<R: Read>(r: &mut R) -> Error {
    match r.read_string() {
        Ok(reason) => Error::Protocol(format!("server refused the connection: {reason}")),
        Err(e) => crate::proto::classify(e),
    }
}

pub(crate) fn has_username(config: &Config) -> bool {
    config.username.as_deref().is_some_and(|u| !u.is_empty())
}

pub(crate) fn choose_security(types: &[u8], config: &Config) -> Result<u8, Error> {
    let have_password = config.password.is_some();
    if has_username(config) && have_password && types.contains(&SEC_APPLE_DH) {
        return Ok(SEC_APPLE_DH);
    }
    if have_password && types.contains(&SEC_VNC) {
        return Ok(SEC_VNC);
    }
    if types.contains(&SEC_NONE) {
        return Ok(SEC_NONE);
    }
    if types.contains(&SEC_APPLE_DH) {
        return Err(Error::CredentialsRequired(
            CredentialKind::UsernameAndPassword,
        ));
    }
    if types.contains(&SEC_VNC) {
        return Err(Error::CredentialsRequired(CredentialKind::Password));
    }
    Err(Error::UnsupportedSecurity(types.to_vec()))
}

fn security_result<R: Read>(r: &mut R, minor: u32) -> Result<(), Error> {
    match r.read_u32().ctx()? {
        0 => Ok(()),
        _ if minor >= 8 => {
            // Some servers close without a reason; still report the failure.
            Err(Error::AuthFailed(r.read_string().unwrap_or_default()))
        }
        _ => Err(Error::AuthFailed(String::new())),
    }
}

/// The VNC-auth DES key: the password's first 8 bytes, zero-padded, with
/// each byte's bits reversed.
pub(crate) fn vnc_des_key(password: &str) -> [u8; 8] {
    let mut key = [0u8; 8];
    for (k, b) in key.iter_mut().zip(password.as_bytes()) {
        *k = b.reverse_bits();
    }
    key
}

pub(crate) fn vnc_auth_response(password: &str, challenge: &[u8; 16]) -> [u8; 16] {
    let des = Des::new(&vnc_des_key(password).into());
    let mut out = *challenge;
    for block in out.as_chunks_mut::<8>().0 {
        des.encrypt_block(block.into());
    }
    out
}

fn vnc_auth<R: Read, W: Write>(r: &mut R, w: &mut W, password: &str) -> Result<(), Error> {
    let challenge: [u8; 16] = r.read_fixed().ctx()?;
    w.write_all(&vnc_auth_response(password, &challenge))
        .ctx()?;
    w.flush().ctx()
}

/// Left-pad a big-endian number to `len` bytes.
pub(crate) fn to_fixed_be(n: &BigUint, len: usize) -> Vec<u8> {
    let bytes = n.to_bytes_be();
    let mut out = vec![0u8; len.saturating_sub(bytes.len())];
    out.extend_from_slice(&bytes[bytes.len().saturating_sub(len)..]);
    out
}

pub(crate) fn random_bytes(buf: &mut [u8]) -> Result<(), Error> {
    getrandom::fill(buf)
        .map_err(|e| Error::Io(std::io::Error::other(format!("no system randomness: {e}"))))
}

/// The 128-byte Apple DH credential block: username in the first 64 bytes,
/// password in the last 64, each NUL-terminated over random padding.
pub(crate) fn apple_credentials(username: &str, password: &str) -> Result<[u8; 128], Error> {
    let mut block = [0u8; 128];
    random_bytes(&mut block)?;
    for (half, text) in block
        .as_chunks_mut::<64>()
        .0
        .iter_mut()
        .zip([username, password])
    {
        let bytes = &text.as_bytes()[..text.len().min(63)];
        half[..bytes.len()].copy_from_slice(bytes);
        half[bytes.len()] = 0;
    }
    Ok(block)
}

fn apple_dh_auth<R: Read, W: Write>(
    r: &mut R,
    w: &mut W,
    username: &str,
    password: &str,
) -> Result<(), Error> {
    let generator = r.read_u16().ctx()?;
    let key_len = r.read_u16().ctx()? as usize;
    if key_len == 0 || key_len > MAX_DH_KEY_LEN {
        return Err(Error::Protocol(format!(
            "bad Diffie-Hellman key length {key_len}"
        )));
    }
    let prime = BigUint::from_bytes_be(&r.read_vec(key_len).ctx()?);
    let server_public = BigUint::from_bytes_be(&r.read_vec(key_len).ctx()?);
    if prime <= BigUint::from(2u32) {
        return Err(Error::Protocol("bad Diffie-Hellman prime".into()));
    }

    let mut private = vec![0u8; key_len];
    random_bytes(&mut private)?;
    let private = BigUint::from_bytes_be(&private) % &prime;
    let public = BigUint::from(generator).modpow(&private, &prime);
    let shared = server_public.modpow(&private, &prime);
    let key = Md5::digest(to_fixed_be(&shared, key_len));

    let mut creds = apple_credentials(username, password)?;
    let aes = Aes128::new_from_slice(&key).expect("MD5 digest is 16 bytes");
    for block in creds.as_chunks_mut::<16>().0 {
        aes.encrypt_block(block.into());
    }
    w.write_all(&creds).ctx()?;
    w.write_all(&to_fixed_be(&public, key_len)).ctx()?;
    w.flush().ctx()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(user: Option<&str>, pass: Option<&str>) -> Config {
        Config {
            username: user.map(Into::into),
            password: pass.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn vnc_auth_known_vector() {
        // Checked against libvncclient's rfbClientEncryptBytes and OpenSSL
        // DES-ECB with the bit-reversed key 0e86ceceeef64e26.
        let resp = vnc_auth_response("password", &[0u8; 16]);
        let hex: String = resp.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "ff97502e9422f089ff97502e9422f089");
    }

    #[test]
    fn vnc_key_truncates_and_reverses() {
        assert_eq!(
            vnc_des_key("\x01\x7flongerthan8"),
            [0x80, 0xfe, 0x36, 0xf6, 0x76, 0xe6, 0xa6, 0x4e]
        );
        assert_eq!(vnc_des_key(""), [0; 8]);
    }

    #[test]
    fn selection_rules() {
        let wayvnc = [129, 5, 30, 2];
        assert_eq!(
            choose_security(&wayvnc, &cfg(Some("u"), Some("p"))).unwrap(),
            30
        );
        assert_eq!(choose_security(&wayvnc, &cfg(None, Some("p"))).unwrap(), 2);
        assert!(matches!(
            choose_security(&wayvnc, &cfg(None, None)),
            Err(Error::CredentialsRequired(
                CredentialKind::UsernameAndPassword
            ))
        ));
        assert!(matches!(
            choose_security(&[30], &cfg(Some("u"), None)),
            Err(Error::CredentialsRequired(
                CredentialKind::UsernameAndPassword
            ))
        ));
        assert!(matches!(
            choose_security(&[2], &cfg(Some("u"), None)),
            Err(Error::CredentialsRequired(CredentialKind::Password))
        ));
        assert_eq!(choose_security(&[30, 2, 1], &cfg(None, None)).unwrap(), 1);
        assert_eq!(choose_security(&[2, 1], &cfg(None, Some("p"))).unwrap(), 2);
        assert!(
            matches!(choose_security(&[5, 129], &cfg(None, None)), Err(Error::UnsupportedSecurity(t)) if t == vec![5, 129])
        );
    }

    #[test]
    fn credentials_layout() {
        let c = apple_credentials("alice", &"x".repeat(100)).unwrap();
        assert_eq!(&c[..6], b"alice\0");
        assert_eq!(&c[64..127], "x".repeat(63).as_bytes());
        assert_eq!(c[127], 0);
    }

    #[test]
    fn fixed_be_padding() {
        assert_eq!(to_fixed_be(&BigUint::from(0x0102u32), 4), vec![0, 0, 1, 2]);
        assert_eq!(to_fixed_be(&BigUint::from(0u32), 2), vec![0, 0]);
    }
}
