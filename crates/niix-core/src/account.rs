//! Who this device is.
//!
//! An account is two key pairs made on the device and never sent anywhere:
//!
//! - the *onion key*, an Ed25519 key whose public half is the device's onion address, and
//! - the *identity key*, the long-term key of the Signal protocol.
//!
//! Tor proves that whoever answers at an address holds its onion key; Signal proves that a
//! message came from the holder of an identity key. The *certificate* ties the two together: the
//! onion key's signature over the identity key. With it, "this identity key belongs to that
//! address" is checkable by anyone, so nobody can present their own identity key under someone
//! else's address.
//!
//! A *contact code* is what people exchange to add each other: the address and the identity key
//! in one string. Adding someone by code pins their identity key from the first message.

use data_encoding::BASE32_NOPAD;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use libsignal_protocol::{IdentityKey, IdentityKeyPair};
use rand::TryRngCore;
use sha3::{Digest, Sha3_256};
use zeroize::Zeroizing;

use crate::db::{Database, DbError};
use crate::onion::OnionAddress;
use crate::random::{self, RandomError};

const CERT_CONTEXT: &[u8] = b"niix-account-certificate-v1";
const CODE_PREFIX: &str = "niix:";
const CODE_VERSION: u8 = 1;
const CODE_CHECK_LEN: usize = 4;
const IDENTITY_KEY_LEN: usize = 33;
const KEY_ONION: &str = "account.onion_key";
const KEY_IDENTITY: &str = "account.identity_key";
const KEY_REGISTRATION: &str = "account.registration_id";

/// Length of an account certificate.
pub const CERTIFICATE_LEN: usize = 64;

/// What can go wrong with accounts and contact codes.
#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    /// The stored account can't be read back.
    #[error("the stored account is damaged")]
    Damaged,
    /// The text isn't a contact code, or was mistyped.
    #[error("not a valid contact code")]
    BadCode,
    /// The code is from a newer version of NiiX.
    #[error("this contact code needs a newer version of NiiX")]
    NewerCode,
    /// The database failed.
    #[error(transparent)]
    Db(#[from] DbError),
    /// No randomness.
    #[error(transparent)]
    Random(#[from] RandomError),
}

/// This device's keys.
pub struct Account {
    onion_key: SigningKey,
    identity: IdentityKeyPair,
    registration_id: u32,
}

impl Account {
    /// Makes a new account. Nothing is stored until [`Account::save`].
    pub fn generate() -> Result<Self, AccountError> {
        let seed = Zeroizing::new(random::array::<32>()?);
        let mut rng = rand::rngs::OsRng.unwrap_err();
        let registration = u32::from_be_bytes(random::array()?);
        Ok(Self {
            onion_key: SigningKey::from_bytes(&seed),
            identity: IdentityKeyPair::generate(&mut rng),
            // Signal registration ids are 14 bits, and never zero.
            registration_id: (registration % 16_380).saturating_add(1),
        })
    }

    /// Stores the account in the (encrypted) database.
    pub fn save(&self, db: &Database) -> Result<(), AccountError> {
        let seed = Zeroizing::new(self.onion_key.to_bytes());
        let identity = Zeroizing::new(self.identity.serialize().into_vec());
        db.set_setting(KEY_ONION, seed.as_ref())?;
        db.set_setting(KEY_IDENTITY, &identity)?;
        db.set_setting(KEY_REGISTRATION, &self.registration_id.to_be_bytes())?;
        Ok(())
    }

    /// The stored account, or `None` if this device has none yet.
    pub fn load(db: &Database) -> Result<Option<Self>, AccountError> {
        let (Some(seed), Some(identity), Some(registration)) =
            (db.setting(KEY_ONION)?, db.setting(KEY_IDENTITY)?, db.setting(KEY_REGISTRATION)?)
        else {
            return Ok(None);
        };
        let seed = Zeroizing::new(seed);
        let identity = Zeroizing::new(identity);
        let seed: &[u8; 32] = seed.as_slice().try_into().map_err(|_| AccountError::Damaged)?;
        let registration: [u8; 4] = registration.as_slice().try_into().map_err(|_| AccountError::Damaged)?;
        Ok(Some(Self {
            onion_key: SigningKey::from_bytes(seed),
            identity: IdentityKeyPair::try_from(identity.as_slice()).map_err(|_| AccountError::Damaged)?,
            registration_id: u32::from_be_bytes(registration),
        }))
    }

    /// The address others reach this device at.
    pub fn address(&self) -> OnionAddress {
        OnionAddress::from_public_key(&self.onion_key.verifying_key())
    }

    /// The onion key, for the transport to run the onion service with.
    pub fn onion_key(&self) -> &SigningKey {
        &self.onion_key
    }

    /// The Signal identity key pair.
    pub fn identity(&self) -> &IdentityKeyPair {
        &self.identity
    }

    /// The Signal registration id.
    pub fn registration_id(&self) -> u32 {
        self.registration_id
    }

    /// The proof that this account's identity key belongs to its address.
    pub fn certificate(&self) -> [u8; CERTIFICATE_LEN] {
        self.onion_key.sign(&certificate_message(self.identity.identity_key())).to_bytes()
    }

    /// The code to give to someone so they can add this account.
    pub fn contact_code(&self) -> ContactCode {
        ContactCode { address: self.address(), identity_key: *self.identity.identity_key() }
    }
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Account({:?})", self.address())
    }
}

fn certificate_message(identity_key: &IdentityKey) -> Vec<u8> {
    let key = identity_key.serialize();
    let mut message = Vec::with_capacity(CERT_CONTEXT.len().saturating_add(key.len()));
    message.extend_from_slice(CERT_CONTEXT);
    message.extend_from_slice(&key);
    message
}

/// True if `certificate` proves that `identity_key` belongs to `address`.
pub fn verify_certificate(address: &OnionAddress, identity_key: &IdentityKey, certificate: &[u8]) -> bool {
    let Ok(certificate) = <[u8; CERTIFICATE_LEN]>::try_from(certificate) else {
        return false;
    };
    let Ok(key) = VerifyingKey::from_bytes(address.public_key_bytes()) else {
        return false;
    };
    key.verify_strict(&certificate_message(identity_key), &Signature::from_bytes(&certificate)).is_ok()
}

/// An address together with the identity key that goes with it: what two people exchange.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ContactCode {
    /// Where to reach them.
    pub address: OnionAddress,
    /// The key their messages must come from.
    pub identity_key: IdentityKey,
}

impl ContactCode {
    /// Parses a code, tolerating surrounding space, any letter case, and a missing `niix:`.
    pub fn parse(text: &str) -> Result<Self, AccountError> {
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
        let body = compact.strip_prefix(&CODE_PREFIX.to_ascii_uppercase()).unwrap_or(&compact);
        let raw = BASE32_NOPAD.decode(body.as_bytes()).map_err(|_| AccountError::BadCode)?;
        let (payload, check) =
            raw.split_at_checked(raw.len().saturating_sub(CODE_CHECK_LEN)).ok_or(AccountError::BadCode)?;
        if check != code_check(payload) {
            return Err(AccountError::BadCode);
        }
        let (version, rest) = payload.split_first().ok_or(AccountError::BadCode)?;
        if *version != CODE_VERSION {
            return Err(AccountError::NewerCode);
        }
        let (onion, identity) = rest.split_at_checked(32).ok_or(AccountError::BadCode)?;
        if identity.len() != IDENTITY_KEY_LEN {
            return Err(AccountError::BadCode);
        }
        let onion: [u8; 32] = onion.try_into().map_err(|_| AccountError::BadCode)?;
        let key = VerifyingKey::from_bytes(&onion).map_err(|_| AccountError::BadCode)?;
        Ok(Self {
            address: OnionAddress::from_public_key(&key),
            identity_key: IdentityKey::decode(identity).map_err(|_| AccountError::BadCode)?,
        })
    }
}

impl std::fmt::Display for ContactCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut raw = Vec::with_capacity(1 + 32 + IDENTITY_KEY_LEN + CODE_CHECK_LEN);
        raw.push(CODE_VERSION);
        raw.extend_from_slice(self.address.public_key_bytes());
        raw.extend_from_slice(&self.identity_key.serialize());
        let check = code_check(&raw);
        raw.extend_from_slice(&check);
        write!(f, "{CODE_PREFIX}{}", BASE32_NOPAD.encode(&raw).to_ascii_lowercase())
    }
}

impl std::fmt::Debug for ContactCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ContactCode({:?})", self.address)
    }
}

impl std::str::FromStr for ContactCode {
    type Err = AccountError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Catches typos; not a secret.
fn code_check(payload: &[u8]) -> [u8; CODE_CHECK_LEN] {
    let mut hasher = Sha3_256::new();
    hasher.update(b"niix-contact-code-v1");
    hasher.update(payload);
    let digest = hasher.finalize();
    let mut out = [0u8; CODE_CHECK_LEN];
    out.copy_from_slice(digest.get(..CODE_CHECK_LEN).unwrap_or(&[0; CODE_CHECK_LEN]));
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn account_survives_storage() {
        let db = Database::open_in_memory(&[1; 32]).unwrap();
        assert!(Account::load(&db).unwrap().is_none());
        let account = Account::generate().unwrap();
        account.save(&db).unwrap();
        let loaded = Account::load(&db).unwrap().unwrap();
        assert_eq!(loaded.address(), account.address());
        assert_eq!(loaded.identity().identity_key(), account.identity().identity_key());
        assert_eq!(loaded.registration_id(), account.registration_id());
        assert!((1..=16_380).contains(&account.registration_id()));
        assert_ne!(Account::generate().unwrap().address(), account.address());
    }

    #[test]
    fn certificate_binds_identity_to_address() {
        let alice = Account::generate().unwrap();
        let mallory = Account::generate().unwrap();
        let cert = alice.certificate();
        assert!(verify_certificate(&alice.address(), alice.identity().identity_key(), &cert));
        // Mallory can't use her own identity key under Alice's address, or Alice's key under hers.
        assert!(!verify_certificate(&alice.address(), mallory.identity().identity_key(), &cert));
        assert!(!verify_certificate(&alice.address(), mallory.identity().identity_key(), &mallory.certificate()));
        assert!(!verify_certificate(&mallory.address(), alice.identity().identity_key(), &cert));
        assert!(!verify_certificate(&alice.address(), alice.identity().identity_key(), &cert[..63]));
    }

    #[test]
    fn contact_code_round_trips_and_catches_typos() {
        let account = Account::generate().unwrap();
        let code = account.contact_code();
        let text = code.to_string();
        assert!(text.starts_with("niix:"));
        assert_eq!(ContactCode::parse(&text).unwrap(), code);
        assert_eq!(ContactCode::parse(&format!("  {}\n", text.to_uppercase())).unwrap(), code);
        assert_eq!(ContactCode::parse(text.trim_start_matches("niix:")).unwrap(), code);
        let spaced: String = text.chars().flat_map(|c| [c, ' ']).collect();
        assert_eq!(ContactCode::parse(&spaced).unwrap(), code);

        let mut chars: Vec<char> = text.chars().collect();
        let i = 20;
        chars[i] = if chars[i] == 'a' { 'b' } else { 'a' };
        let typo: String = chars.into_iter().collect();
        assert!(matches!(ContactCode::parse(&typo), Err(AccountError::BadCode)));
        assert!(matches!(ContactCode::parse(""), Err(AccountError::BadCode)));
        assert!(matches!(ContactCode::parse("niix:abc"), Err(AccountError::BadCode)));
        assert!(matches!(ContactCode::parse("not a code!"), Err(AccountError::BadCode)));
    }
}
