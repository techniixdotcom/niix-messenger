//! Signed update notices.
//!
//! A release publishes a short text file saying what the newest version is, where to get it,
//! and its SHA-256. The file is signed with the project's update key (Ed25519), whose public
//! half is built into the app. A new version is announced only if the notice is signed by that
//! key, is for this platform and is newer than what is running. NiiX doesn't download or
//! install it: the user does, and Android installs it only if it is signed by the same
//! developer certificate as the installed app. (An app that installs its own updates is the
//! kind Play Protect warns about.)

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

const HEADER: &str = "niix-update-v1";
const SIGNATURE_FIELD: &str = "signature=";
/// The largest update a notice may announce.
pub const MAX_UPDATE_BYTES: u64 = 512 * 1024 * 1024;
/// The largest notice that is read.
pub const MAX_NOTICE_BYTES: u64 = 16 * 1024;

/// What can be wrong with a notice or a download.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum UpdateError {
    /// Not a notice, or one missing something.
    #[error("not an update notice")]
    Malformed,
    /// Not signed by the update key.
    #[error("the update notice isn't signed by NiiX's update key")]
    BadSignature,
    /// The build has no update key, so it can't check notices.
    #[error("this build can't check for updates")]
    NoKey,
    /// The download isn't what the notice said.
    #[error("the download doesn't match the update notice")]
    Mismatch,
}

/// What a signed notice announces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// Which build it is for: `android` or `linux`.
    pub platform: String,
    /// The version, as people read it.
    pub version: String,
    /// The version as a number that only ever goes up: Android's version code.
    pub code: u64,
    /// Where to download it: https only.
    pub url: String,
    /// The download's SHA-256.
    pub sha256: [u8; 32],
    /// The download's size in bytes.
    pub size: u64,
    /// What changed, in a line or two.
    pub notes: String,
}

impl Notice {
    fn body(&self) -> String {
        let notes = self.notes.replace(['\n', '\r'], " ");
        format!(
            "{HEADER}\nplatform={}\nversion={}\ncode={}\nurl={}\nsha256={}\nsize={}\nnotes={}\n",
            self.platform,
            self.version,
            self.code,
            self.url,
            hex(&self.sha256),
            self.size,
            notes
        )
    }

    /// The notice as published: its fields, then the update key's signature over them.
    pub fn sign(&self, key: &SigningKey) -> String {
        let body = self.body();
        let signature = key.sign(body.as_bytes());
        format!("{body}{SIGNATURE_FIELD}{}\n", BASE64.encode(signature.to_bytes()))
    }

    /// Checks a notice against each of `keys`, as [`Notice::verify`] does with one.
    pub fn verify_any(text: &str, keys: &[VerifyingKey]) -> Result<Self, UpdateError> {
        let mut last = UpdateError::NoKey;
        for key in keys {
            match Self::verify(text, key) {
                Ok(notice) => return Ok(notice),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Reads a published notice and checks its signature against `key`.
    pub fn verify(text: &str, key: &VerifyingKey) -> Result<Self, UpdateError> {
        let at = text.rfind(SIGNATURE_FIELD).ok_or(UpdateError::Malformed)?;
        let (body, signature) = text.split_at(at);
        let signature = signature.strip_prefix(SIGNATURE_FIELD).ok_or(UpdateError::Malformed)?.trim();
        let signature: [u8; 64] =
            BASE64.decode(signature).ok().and_then(|s| s.try_into().ok()).ok_or(UpdateError::Malformed)?;
        key.verify_strict(body.as_bytes(), &Signature::from_bytes(&signature))
            .map_err(|_| UpdateError::BadSignature)?;

        let mut lines = body.lines();
        if lines.next() != Some(HEADER) {
            return Err(UpdateError::Malformed);
        }
        let mut field = |name: &str| -> Result<String, UpdateError> {
            let line = lines.next().ok_or(UpdateError::Malformed)?;
            line.strip_prefix(name).and_then(|l| l.strip_prefix('=')).map(str::to_owned).ok_or(UpdateError::Malformed)
        };
        let platform = field("platform")?;
        let version = field("version")?;
        let code = field("code")?.parse().map_err(|_| UpdateError::Malformed)?;
        let url = field("url")?;
        let sha256 = unhex(&field("sha256")?).ok_or(UpdateError::Malformed)?;
        let size = field("size")?.parse().map_err(|_| UpdateError::Malformed)?;
        let notes = field("notes")?;
        if !url.starts_with("https://") || size == 0 || size > MAX_UPDATE_BYTES || version.is_empty() {
            return Err(UpdateError::Malformed);
        }
        Ok(Self { platform, version, code, url, sha256, size, notes })
    }
}

/// Reads the public half of an update key, as [`public_key_text`] writes it.
pub fn decode_public_key(text: &str) -> Option<VerifyingKey> {
    let bytes: [u8; 32] = BASE64.decode(text.trim()).ok()?.try_into().ok()?;
    VerifyingKey::from_bytes(&bytes).ok()
}

/// The update key built into this app, if the build was given one.
pub fn built_in_key() -> Result<VerifyingKey, UpdateError> {
    option_env!("NIIX_UPDATE_KEY").and_then(decode_public_key).ok_or(UpdateError::NoKey)
}

/// The keys an update notice may be signed with: the update key, and the standby key, whose
/// secret half is kept apart, offline, for if the update key is ever lost.
pub fn built_in_keys() -> Result<Vec<VerifyingKey>, UpdateError> {
    let mut keys = vec![built_in_key()?];
    keys.extend(option_env!("NIIX_UPDATE_STANDBY_KEY").and_then(decode_public_key));
    Ok(keys)
}

/// Where this build looks for the notice of the newest pre-release, if it was given a place.
pub fn built_in_prerelease_url() -> Option<&'static str> {
    option_env!("NIIX_UPDATE_PRE_URL").filter(|u| u.starts_with("https://"))
}

/// Where this build looks for its update notice, if it was given a place.
pub fn built_in_notice_url() -> Option<&'static str> {
    option_env!("NIIX_UPDATE_URL").filter(|u| u.starts_with("https://"))
}

/// A version such as `1.2.3` as a number that grows with every release: what Android calls
/// the version code. Each part may go up to 99 below the first.
pub fn version_code(version: &str) -> Option<u64> {
    let mut parts = version.split('.').map(|p| p.parse::<u64>().ok());
    let (major, minor, patch) = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() || minor > 99 || patch > 99 {
        return None;
    }
    major.checked_mul(10_000)?.checked_add(minor.checked_mul(100)?)?.checked_add(patch)
}

/// This build's version code.
pub fn current_code() -> u64 {
    version_code(env!("CARGO_PKG_VERSION")).unwrap_or(0)
}

/// The hosts update notices and updates may be fetched from: GitHub's releases.
pub const UPDATE_HOSTS: [&str; 3] =
    ["github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"];

/// The public half of an update key, as it is given to a build.
pub fn public_key_text(key: &SigningKey) -> String {
    BASE64.encode(key.verifying_key().to_bytes())
}

/// The start of an Ed25519 private key in PKCS#8 (RFC 8410): a version, the algorithm, and the
/// 32-byte seed's own header. What follows is the seed.
const PKCS8_V1: [u8; 16] =
    [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
/// The same in PKCS#8 version 2, which also carries the public key after the seed.
const PKCS8_V2: [u8; 16] =
    [0x30, 0x51, 0x02, 0x01, 0x01, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
/// What comes between the seed and the public key in version 2.
const PKCS8_V2_PUBLIC: [u8; 3] = [0x81, 0x21, 0x00];

/// Reads an update key's secret half as written by [`secret_key_text`], or as the PEM file
/// `openssl genpkey -algorithm ed25519` writes, which the old app's build script made.
pub fn parse_secret_key(text: &str) -> Option<SigningKey> {
    let text = text.trim();
    if text.starts_with("-----BEGIN PRIVATE KEY-----") {
        return parse_pkcs8_pem(text);
    }
    let bytes: [u8; 32] = BASE64.decode(text).ok()?.try_into().ok()?;
    Some(SigningKey::from_bytes(&bytes))
}

fn parse_pkcs8_pem(text: &str) -> Option<SigningKey> {
    let mut lines = text.lines().map(str::trim);
    if lines.next()? != "-----BEGIN PRIVATE KEY-----" {
        return None;
    }
    let mut body = String::new();
    let mut ended = false;
    for line in lines {
        if line == "-----END PRIVATE KEY-----" {
            ended = true;
            break;
        }
        body.push_str(line);
    }
    if !ended {
        return None;
    }
    let der = BASE64.decode(body).ok()?;
    let (head, rest) = der.split_at_checked(16)?;
    let (seed, tail) = rest.split_at_checked(32)?;
    let key = SigningKey::from_bytes(&<[u8; 32]>::try_from(seed).ok()?);
    if head == PKCS8_V1 && tail.is_empty() {
        return Some(key);
    }
    // Version 2 carries the public key too: it must be this key's.
    let (marker, public) = tail.split_at_checked(3)?;
    (head == PKCS8_V2 && marker == PKCS8_V2_PUBLIC && public == key.verifying_key().to_bytes()).then_some(key)
}

/// An update key's secret half, for keeping safe.
pub fn secret_key_text(key: &SigningKey) -> String {
    BASE64.encode(key.to_bytes())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(text.as_bytes().chunks_exact(2)) {
        *slot = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_old_apps_pem_key() {
        // Made for this test with `openssl genpkey -algorithm ed25519`; it signs nothing real.
        let pem = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIIo7WSagv8E5MZ8mXvvUmtjQXtgU2xDPj4vzxjuUYNvt\n-----END PRIVATE KEY-----\n";
        let key = parse_secret_key(pem).unwrap();
        assert_eq!(public_key_text(&key), "j5MiuOsscX2bMVozhjISmQ0tvriRXZC4YzeMuCVwD9E=");
        assert_eq!(parse_secret_key(&secret_key_text(&key)).unwrap().to_bytes(), key.to_bytes());
        assert!(
            parse_secret_key("-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIE\n-----END PRIVATE KEY-----").is_none()
        );
        assert!(parse_secret_key(&pem.replace("-----END PRIVATE KEY-----\n", "")).is_none());
    }

    fn notice() -> Notice {
        Notice {
            platform: "android".into(),
            version: "0.2.0".into(),
            code: 200,
            url: "https://github.com/example/niix/releases/download/v0.2.0/niix-0.2.0.apk".into(),
            sha256: [0xab; 32],
            size: 42_000_000,
            notes: "Calls.\nAnd more.".into(),
        }
    }

    #[test]
    fn a_signed_notice_reads_back_and_any_change_breaks_it() {
        let key = SigningKey::from_bytes(&crate::random::array().unwrap());
        let text = notice().sign(&key);
        let read = Notice::verify(&text, &key.verifying_key()).unwrap();
        assert_eq!(read.code, 200);
        assert_eq!(read.sha256, [0xab; 32]);
        assert_eq!(read.notes, "Calls. And more.", "one line, always");

        let tampered = text.replace("code=200", "code=201");
        assert_eq!(Notice::verify(&tampered, &key.verifying_key()), Err(UpdateError::BadSignature));
        let pointed_elsewhere = text.replace("github.com/example", "github.com/evil");
        assert_eq!(Notice::verify(&pointed_elsewhere, &key.verifying_key()), Err(UpdateError::BadSignature));
        let other = SigningKey::from_bytes(&crate::random::array().unwrap());
        assert_eq!(Notice::verify(&text, &other.verifying_key()), Err(UpdateError::BadSignature));
        assert_eq!(Notice::verify("hello", &key.verifying_key()), Err(UpdateError::Malformed));
        // Signed with either key built in: the update key, or the standby one.
        let both = [other.verifying_key(), key.verifying_key()];
        assert_eq!(Notice::verify_any(&text, &both).unwrap(), read);
        assert_eq!(Notice::verify_any(&text, &both[..1]), Err(UpdateError::BadSignature));
        assert_eq!(Notice::verify_any(&text, &[]), Err(UpdateError::NoKey));
    }

    #[test]
    fn a_notice_must_point_at_https_and_a_sensible_size() {
        let key = SigningKey::from_bytes(&crate::random::array().unwrap());
        let mut plain = notice();
        plain.url = "http://example.com/niix.apk".into();
        assert_eq!(Notice::verify(&plain.sign(&key), &key.verifying_key()), Err(UpdateError::Malformed));
        let mut huge = notice();
        huge.size = MAX_UPDATE_BYTES + 1;
        assert_eq!(Notice::verify(&huge.sign(&key), &key.verifying_key()), Err(UpdateError::Malformed));
    }

    #[test]
    fn version_codes_only_go_up() {
        assert_eq!(version_code("0.1.0"), Some(100));
        assert_eq!(version_code("1.2.3"), Some(10_203));
        assert!(version_code("1.10.0") > version_code("1.9.99"));
        assert!(version_code("2.0.0") > version_code("1.99.99"));
        assert_eq!(version_code("1.100.0"), None);
        assert_eq!(version_code("1.2"), None);
        assert_eq!(version_code("1.2.3.4"), None);
        assert!(current_code() > 0);
    }

    #[test]
    fn keys_round_trip_as_text() {
        let key = SigningKey::from_bytes(&crate::random::array().unwrap());
        let back = parse_secret_key(&secret_key_text(&key)).unwrap();
        assert_eq!(public_key_text(&back), public_key_text(&key));
    }
}
