use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

const HEADER: &str = "niix-update-v1";
const SIGNATURE_FIELD: &str = "signature=";
pub const MAX_UPDATE_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_NOTICE_BYTES: u64 = 16 * 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum UpdateError {
    #[error("not an update notice")]
    Malformed,
    #[error("the update notice isn't signed by NiiX's update key")]
    BadSignature,
    #[error("this build can't check for updates")]
    NoKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub platform: String,
    pub version: String,
    pub code: u64,
    pub url: String,
    pub sha256: [u8; 32],
    pub size: u64,
    pub notes: String,
}

// ---- Notice ----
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

    pub fn sign(&self, key: &SigningKey) -> String {
        let body = self.body();
        let signature = key.sign(body.as_bytes());
        format!("{body}{SIGNATURE_FIELD}{}\n", BASE64.encode(signature.to_bytes()))
    }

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

pub fn decode_public_key(text: &str) -> Option<VerifyingKey> {
    let bytes: [u8; 32] = BASE64.decode(text.trim()).ok()?.try_into().ok()?;
    VerifyingKey::from_bytes(&bytes).ok()
}

pub fn built_in_key() -> Result<VerifyingKey, UpdateError> {
    option_env!("NIIX_UPDATE_KEY").and_then(decode_public_key).ok_or(UpdateError::NoKey)
}

pub fn built_in_keys() -> Result<Vec<VerifyingKey>, UpdateError> {
    let mut keys = vec![built_in_key()?];
    keys.extend(option_env!("NIIX_UPDATE_STANDBY_KEY").and_then(decode_public_key));
    Ok(keys)
}

pub fn built_in_prerelease_url() -> Option<&'static str> {
    option_env!("NIIX_UPDATE_PRE_URL").filter(|u| u.starts_with("https://"))
}

pub fn built_in_notice_url() -> Option<&'static str> {
    option_env!("NIIX_UPDATE_URL").filter(|u| u.starts_with("https://"))
}

pub fn version_code(version: &str) -> Option<u64> {
    let mut parts = version.split('.').map(|p| p.parse::<u64>().ok());
    let (major, minor, patch) = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() || minor > 99 || patch > 99 {
        return None;
    }
    major.checked_mul(10_000)?.checked_add(minor.checked_mul(100)?)?.checked_add(patch)
}

pub fn current_code() -> u64 {
    version_code(env!("CARGO_PKG_VERSION")).unwrap_or(0)
}

pub const UPDATE_HOSTS: [&str; 3] =
    ["github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"];

pub fn public_key_text(key: &SigningKey) -> String {
    BASE64.encode(key.verifying_key().to_bytes())
}

const PKCS8_V1: [u8; 16] =
    [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
const PKCS8_V2: [u8; 16] =
    [0x30, 0x51, 0x02, 0x01, 0x01, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
const PKCS8_V2_PUBLIC: [u8; 3] = [0x81, 0x21, 0x00];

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
    let (marker, public) = tail.split_at_checked(3)?;
    (head == PKCS8_V2 && marker == PKCS8_V2_PUBLIC && public == key.verifying_key().to_bytes()).then_some(key)
}

pub fn secret_key_text(key: &SigningKey) -> String {
    BASE64.encode(key.to_bytes())
}

fn hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(bytes)
}

fn unhex(text: &str) -> Option<[u8; 32]> {
    data_encoding::HEXLOWER_PERMISSIVE.decode(text.as_bytes()).ok()?.try_into().ok()
}

// ---- Tests ----
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_old_apps_pem_key() {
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
