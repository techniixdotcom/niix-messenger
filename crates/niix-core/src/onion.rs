use data_encoding::BASE32_NOPAD;
use sha3::{Digest, Sha3_256};

pub const ADDRESS_CHARS: usize = 56;
const VERSION: u8 = 3;
const SUFFIX: &str = ".onion";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum OnionError {
    #[error("not an onion address")]
    Malformed,
    #[error("onion address checksum mismatch")]
    Checksum,
    #[error("unsupported onion address version")]
    Version,
    #[error("onion address holds an invalid key")]
    Key,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OnionAddress([u8; 32]);

// ---- OnionAddress ----
impl OnionAddress {
    pub fn from_public_key(public_key: &ed25519_dalek::VerifyingKey) -> Self {
        Self(public_key.to_bytes())
    }

    pub fn from_public_key_bytes(bytes: &[u8]) -> Result<Self, OnionError> {
        let key: [u8; 32] = bytes.try_into().map_err(|_| OnionError::Malformed)?;
        ed25519_dalek::VerifyingKey::from_bytes(&key).map_err(|_| OnionError::Key)?;
        Ok(Self(key))
    }

    pub fn parse(text: &str) -> Result<Self, OnionError> {
        let text = text.trim();
        let lower = text.to_ascii_lowercase();
        let body = lower.strip_suffix(SUFFIX).unwrap_or(&lower);
        if body.len() != ADDRESS_CHARS {
            return Err(OnionError::Malformed);
        }
        let raw = BASE32_NOPAD.decode(body.to_ascii_uppercase().as_bytes()).map_err(|_| OnionError::Malformed)?;
        let raw: [u8; 35] = raw.try_into().map_err(|_| OnionError::Malformed)?;
        let (key, rest) = raw.split_at(32);
        let key: [u8; 32] = key.try_into().map_err(|_| OnionError::Malformed)?;
        let (sum, version) = rest.split_at(2);
        if version != [VERSION] {
            return Err(OnionError::Version);
        }
        if sum != checksum(&key) {
            return Err(OnionError::Checksum);
        }
        ed25519_dalek::VerifyingKey::from_bytes(&key).map_err(|_| OnionError::Key)?;
        Ok(Self(key))
    }

    pub fn public_key_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn to_base32(&self) -> String {
        let mut raw = Vec::with_capacity(35);
        raw.extend_from_slice(&self.0);
        raw.extend_from_slice(&checksum(&self.0));
        raw.push(VERSION);
        BASE32_NOPAD.encode(&raw).to_ascii_lowercase()
    }
}

impl std::fmt::Display for OnionAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{SUFFIX}", self.to_base32())
    }
}

impl std::fmt::Debug for OnionAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = self.to_base32();
        write!(f, "OnionAddress({}…)", text.get(..6).unwrap_or_default())
    }
}

impl std::str::FromStr for OnionAddress {
    type Err = OnionError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

fn checksum(key: &[u8; 32]) -> [u8; 2] {
    let mut hasher = Sha3_256::new();
    hasher.update(b".onion checksum");
    hasher.update(key);
    hasher.update([VERSION]);
    let digest = hasher.finalize();
    let mut out = [0u8; 2];
    out.copy_from_slice(digest.get(..2).unwrap_or(&[0, 0]));
    out
}

// ---- Tests ----
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const REAL: &str = "duckduckgogg42xjoc72x3sjasowoarfbgcmvfimaftt6twagswzczad";

    #[test]
    fn accepts_a_real_address_in_every_spelling() {
        let a = OnionAddress::parse(REAL).unwrap();
        assert_eq!(a.to_base32(), REAL);
        assert_eq!(a.to_string(), format!("{REAL}.onion"));
        assert_eq!(OnionAddress::parse(&format!("{REAL}.onion")).unwrap(), a);
        assert_eq!(OnionAddress::parse(&format!("  {}.ONION\n", REAL.to_uppercase())).unwrap(), a);
        assert_eq!(REAL.parse::<OnionAddress>().unwrap(), a);
    }

    #[test]
    fn rejects_typos_and_junk() {
        let mut typo = REAL.to_string();
        typo.replace_range(10..11, "x");
        assert_eq!(OnionAddress::parse(&typo), Err(OnionError::Checksum));
        assert_eq!(OnionAddress::parse("short"), Err(OnionError::Malformed));
        assert_eq!(OnionAddress::parse(&"1".repeat(56)), Err(OnionError::Malformed));
        assert_eq!(OnionAddress::parse(&format!("{REAL}a")), Err(OnionError::Malformed));
        assert_eq!(OnionAddress::parse(""), Err(OnionError::Malformed));
    }

    #[test]
    fn round_trips_a_fresh_key() {
        let seed: [u8; 32] = crate::random::array().unwrap();
        let key = ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key();
        let address = OnionAddress::from_public_key(&key);
        assert_eq!(OnionAddress::parse(&address.to_string()).unwrap(), address);
        assert_eq!(address.public_key_bytes(), &key.to_bytes());
        assert!(!format!("{address:?}").contains(&address.to_base32()));
    }
}
