//! The key hierarchy that protects everything at rest.
//!
//! One random 32-byte *master key* encrypts the database and everything else, through keys
//! derived from it per purpose ([`MasterKey::derive`]). The master key itself is stored only
//! wrapped, in a small *vault* file, under a key made from two things:
//!
//! - a *device secret* the platform keeps for us (the Android Keystore, the desktop keyring), so
//!   a copy of the files alone is useless on another device, and
//! - the passcode, if one is set, stretched with Argon2id, so the files plus the device are still
//!   useless without it.
//!
//! Changing the passcode rewraps the master key; nothing else is re-encrypted.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::random::{self, RandomError};

/// Length of every symmetric key in the hierarchy.
pub const KEY_LEN: usize = 32;
/// Length of the device secret a platform must supply.
pub const DEVICE_SECRET_LEN: usize = 32;
/// The fewest characters a passcode may have.
pub const MIN_PASSCODE_CHARS: usize = 6;

const MAGIC: &[u8; 5] = b"NIIXV";
const FORMAT_VERSION: u8 = 1;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const HEADER_LEN: usize = MAGIC.len() + 1 + 1 + 12 + SALT_LEN;
const VAULT_LEN: usize = HEADER_LEN + NONCE_LEN + KEY_LEN + TAG_LEN;
const KEK_INFO: &[u8] = b"niix/vault/kek/v1";

/// What can go wrong opening or making a vault.
#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    /// The passcode is wrong, or the device secret isn't the one the vault was made with. The two
    /// are indistinguishable on purpose.
    #[error("wrong passcode")]
    WrongPasscode,
    /// The vault needs a passcode and none was given, or the other way round.
    #[error("passcode required")]
    PasscodeMismatch,
    /// The passcode is shorter than [`MIN_PASSCODE_CHARS`].
    #[error("passcode too short")]
    PasscodeTooShort,
    /// The bytes aren't a vault this version understands.
    #[error("unreadable vault")]
    Malformed,
    /// The key-stretching parameters are outside what this build accepts.
    #[error("unsupported key-stretching parameters")]
    BadParams,
    /// No randomness.
    #[error(transparent)]
    Random(#[from] RandomError),
}

/// Argon2id cost parameters, stored in the vault so they can be raised later without breaking
/// existing vaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfParams {
    /// Memory, in KiB.
    pub memory_kib: u32,
    /// Passes over the memory.
    pub passes: u32,
    /// Lanes.
    pub lanes: u32,
}

impl KdfParams {
    /// What new vaults use: 64 MiB, three passes. About half a second on a mid-range phone.
    pub const DEFAULT: Self = Self { memory_kib: 64 * 1024, passes: 3, lanes: 1 };
    /// The floor: a vault claiming less is refused rather than opened weakly.
    const MIN_MEMORY_KIB: u32 = 8 * 1024;
    /// The ceiling: a tampered vault must not be able to make unlocking exhaust the device.
    const MAX_MEMORY_KIB: u32 = 1024 * 1024;
    const MAX_PASSES: u32 = 16;
    const MAX_LANES: u32 = 8;

    fn validate(self) -> Result<Self, VaultError> {
        let ok = (Self::MIN_MEMORY_KIB..=Self::MAX_MEMORY_KIB).contains(&self.memory_kib)
            && (1..=Self::MAX_PASSES).contains(&self.passes)
            && (1..=Self::MAX_LANES).contains(&self.lanes);
        if ok { Ok(self) } else { Err(VaultError::BadParams) }
    }
}

/// The key everything else hangs from. Wiped from memory when dropped.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct MasterKey([u8; KEY_LEN]);

impl MasterKey {
    /// A key for one purpose. Different labels give unrelated keys, so no key is ever used for
    /// two things.
    pub fn derive(&self, label: &str) -> Zeroizing<[u8; KEY_LEN]> {
        let mut out = Zeroizing::new([0u8; KEY_LEN]);
        let hk = Hkdf::<Sha256>::new(Some(b"niix/master/v1"), &self.0);
        // Cannot fail: 32 bytes is far below HKDF-SHA256's output limit.
        let _ = hk.expand(label.as_bytes(), out.as_mut());
        out
    }
}

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MasterKey(..)")
    }
}

/// The wrapped master key, as stored on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vault {
    has_passcode: bool,
    params: KdfParams,
    salt: [u8; SALT_LEN],
    nonce: [u8; NONCE_LEN],
    wrapped: [u8; KEY_LEN + TAG_LEN],
}

impl Vault {
    /// Makes a new master key and the vault that holds it.
    pub fn create(
        passcode: Option<&str>,
        device_secret: &[u8; DEVICE_SECRET_LEN],
        params: KdfParams,
    ) -> Result<(Self, MasterKey), VaultError> {
        let master = MasterKey(random::array()?);
        let vault = Self::wrap(&master, passcode, device_secret, params)?;
        Ok((vault, master))
    }

    /// True if opening this vault needs a passcode.
    pub fn has_passcode(&self) -> bool {
        self.has_passcode
    }

    /// Recovers the master key.
    pub fn unlock(
        &self,
        passcode: Option<&str>,
        device_secret: &[u8; DEVICE_SECRET_LEN],
    ) -> Result<MasterKey, VaultError> {
        if passcode.is_some() != self.has_passcode {
            return Err(VaultError::PasscodeMismatch);
        }
        let kek = kek(passcode, device_secret, &self.salt, self.params)?;
        let cipher = XChaCha20Poly1305::new_from_slice(kek.as_ref()).map_err(|_| VaultError::Malformed)?;
        let header = self.header();
        let plain = cipher
            .decrypt(&XNonce::from(self.nonce), Payload { msg: &self.wrapped, aad: &header })
            .map_err(|_| VaultError::WrongPasscode)?;
        let plain = Zeroizing::new(plain);
        let key: [u8; KEY_LEN] = plain.as_slice().try_into().map_err(|_| VaultError::Malformed)?;
        Ok(MasterKey(key))
    }

    /// The same master key under a new passcode (or none), with a fresh salt and nonce.
    pub fn rewrap(
        master: &MasterKey,
        new_passcode: Option<&str>,
        device_secret: &[u8; DEVICE_SECRET_LEN],
        params: KdfParams,
    ) -> Result<Self, VaultError> {
        Self::wrap(master, new_passcode, device_secret, params)
    }

    fn wrap(
        master: &MasterKey,
        passcode: Option<&str>,
        device_secret: &[u8; DEVICE_SECRET_LEN],
        params: KdfParams,
    ) -> Result<Self, VaultError> {
        if let Some(p) = passcode
            && p.chars().count() < MIN_PASSCODE_CHARS
        {
            return Err(VaultError::PasscodeTooShort);
        }
        let params = params.validate()?;
        let mut vault = Self {
            has_passcode: passcode.is_some(),
            params,
            salt: random::array()?,
            nonce: random::array()?,
            wrapped: [0u8; KEY_LEN + TAG_LEN],
        };
        let kek = kek(passcode, device_secret, &vault.salt, params)?;
        let cipher = XChaCha20Poly1305::new_from_slice(kek.as_ref()).map_err(|_| VaultError::Malformed)?;
        let header = vault.header();
        let sealed = cipher
            .encrypt(&XNonce::from(vault.nonce), Payload { msg: &master.0, aad: &header })
            .map_err(|_| VaultError::Malformed)?;
        vault.wrapped = sealed.as_slice().try_into().map_err(|_| VaultError::Malformed)?;
        Ok(vault)
    }

    /// Everything but the nonce and ciphertext. Authenticated, so nobody can turn the passcode
    /// flag off or weaken the parameters without the unwrap failing.
    fn header(&self) -> [u8; HEADER_LEN] {
        let mut out = Vec::with_capacity(HEADER_LEN);
        out.extend_from_slice(MAGIC);
        out.push(FORMAT_VERSION);
        out.push(u8::from(self.has_passcode));
        out.extend_from_slice(&self.params.memory_kib.to_be_bytes());
        out.extend_from_slice(&self.params.passes.to_be_bytes());
        out.extend_from_slice(&self.params.lanes.to_be_bytes());
        out.extend_from_slice(&self.salt);
        let mut header = [0u8; HEADER_LEN];
        header.copy_from_slice(&out);
        header
    }

    /// The vault as it is written to disk.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(VAULT_LEN);
        out.extend_from_slice(&self.header());
        out.extend_from_slice(&self.nonce);
        out.extend_from_slice(&self.wrapped);
        out
    }

    /// Reads a vault back. Checks shape and bounds only; whether it opens is [`Vault::unlock`]'s
    /// business.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, VaultError> {
        if bytes.len() != VAULT_LEN {
            return Err(VaultError::Malformed);
        }
        let mut r = Reader(bytes);
        if r.take::<5>()? != *MAGIC || r.take::<1>()? != [FORMAT_VERSION] {
            return Err(VaultError::Malformed);
        }
        let has_passcode = match r.take::<1>()? {
            [0] => false,
            [1] => true,
            _ => return Err(VaultError::Malformed),
        };
        let params = KdfParams {
            memory_kib: u32::from_be_bytes(r.take()?),
            passes: u32::from_be_bytes(r.take()?),
            lanes: u32::from_be_bytes(r.take()?),
        }
        .validate()?;
        Ok(Self { has_passcode, params, salt: r.take()?, nonce: r.take()?, wrapped: r.take()? })
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], VaultError> {
        let (head, rest) = self.0.split_at_checked(N).ok_or(VaultError::Malformed)?;
        self.0 = rest;
        head.try_into().map_err(|_| VaultError::Malformed)
    }
}

/// The key that wraps the master key: the device secret, and the stretched passcode if there is
/// one, combined so that both are needed.
fn kek(
    passcode: Option<&str>,
    device_secret: &[u8; DEVICE_SECRET_LEN],
    salt: &[u8; SALT_LEN],
    params: KdfParams,
) -> Result<Zeroizing<[u8; KEY_LEN]>, VaultError> {
    let mut ikm = Zeroizing::new(Vec::with_capacity(KEY_LEN + DEVICE_SECRET_LEN));
    if let Some(passcode) = passcode {
        let argon = Argon2::new(
            Algorithm::Argon2id,
            Version::V0x13,
            Params::new(params.memory_kib, params.passes, params.lanes, Some(KEY_LEN))
                .map_err(|_| VaultError::BadParams)?,
        );
        let mut stretched = Zeroizing::new([0u8; KEY_LEN]);
        argon.hash_password_into(passcode.as_bytes(), salt, stretched.as_mut()).map_err(|_| VaultError::BadParams)?;
        ikm.extend_from_slice(stretched.as_ref());
    }
    ikm.extend_from_slice(device_secret);
    let mut out = Zeroizing::new([0u8; KEY_LEN]);
    Hkdf::<Sha256>::new(Some(salt), &ikm).expand(KEK_INFO, out.as_mut()).map_err(|_| VaultError::Malformed)?;
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    const FAST: KdfParams = KdfParams { memory_kib: 8 * 1024, passes: 1, lanes: 1 };
    const DEVICE: [u8; 32] = [7; 32];

    #[test]
    fn opens_with_the_right_passcode_only() {
        let (vault, master) = Vault::create(Some("correct horse"), &DEVICE, FAST).unwrap();
        let again = vault.unlock(Some("correct horse"), &DEVICE).unwrap();
        assert_eq!(master.0, again.0);
        assert!(matches!(vault.unlock(Some("wrong horse"), &DEVICE), Err(VaultError::WrongPasscode)));
        assert!(matches!(vault.unlock(None, &DEVICE), Err(VaultError::PasscodeMismatch)));
    }

    #[test]
    fn is_useless_on_another_device() {
        let (vault, _) = Vault::create(Some("correct horse"), &DEVICE, FAST).unwrap();
        assert!(matches!(vault.unlock(Some("correct horse"), &[8; 32]), Err(VaultError::WrongPasscode)));
        let (open, _) = Vault::create(None, &DEVICE, FAST).unwrap();
        assert!(open.unlock(None, &DEVICE).is_ok());
        assert!(matches!(open.unlock(None, &[8; 32]), Err(VaultError::WrongPasscode)));
    }

    #[test]
    fn survives_disk_and_rejects_tampering() {
        let (vault, master) = Vault::create(Some("correct horse"), &DEVICE, FAST).unwrap();
        let bytes = vault.to_bytes();
        assert_eq!(bytes.len(), VAULT_LEN);
        let read = Vault::from_bytes(&bytes).unwrap();
        assert_eq!(read, vault);
        assert_eq!(read.unlock(Some("correct horse"), &DEVICE).unwrap().0, master.0);

        // Turning the passcode flag off must not open it with the device secret alone.
        let mut no_flag = bytes.clone();
        no_flag[6] = 0;
        assert!(Vault::from_bytes(&no_flag).unwrap().unlock(None, &DEVICE).is_err());
        // Every other single-byte change is caught too.
        for i in 0..bytes.len() {
            let mut bad = bytes.clone();
            bad[i] ^= 0x01;
            let opened = Vault::from_bytes(&bad).and_then(|v| v.unlock(Some("correct horse"), &DEVICE));
            assert!(opened.is_err(), "byte {i} was not authenticated");
        }
        assert!(Vault::from_bytes(&bytes[..bytes.len() - 1]).is_err());
    }

    #[test]
    fn rewrap_changes_the_passcode_and_keeps_the_key() {
        let (vault, master) = Vault::create(Some("first passcode"), &DEVICE, FAST).unwrap();
        let next = Vault::rewrap(&master, Some("second passcode"), &DEVICE, FAST).unwrap();
        assert_ne!(vault, next);
        assert!(next.unlock(Some("first passcode"), &DEVICE).is_err());
        assert_eq!(next.unlock(Some("second passcode"), &DEVICE).unwrap().0, master.0);
        let none = Vault::rewrap(&master, None, &DEVICE, FAST).unwrap();
        assert!(!none.has_passcode());
        assert_eq!(none.unlock(None, &DEVICE).unwrap().0, master.0);
    }

    #[test]
    fn refuses_weak_input() {
        assert!(matches!(Vault::create(Some("12345"), &DEVICE, FAST), Err(VaultError::PasscodeTooShort)));
        let weak = KdfParams { memory_kib: 16, passes: 1, lanes: 1 };
        assert!(matches!(Vault::create(Some("long enough"), &DEVICE, weak), Err(VaultError::BadParams)));
        let huge = KdfParams { memory_kib: u32::MAX, passes: 1, lanes: 1 };
        assert!(matches!(Vault::create(Some("long enough"), &DEVICE, huge), Err(VaultError::BadParams)));
    }

    #[test]
    fn derived_keys_differ_by_purpose() {
        let (_, master) = Vault::create(None, &DEVICE, FAST).unwrap();
        assert_ne!(*master.derive("db"), *master.derive("files"));
        assert_eq!(*master.derive("db"), *master.derive("db"));
        assert_ne!(*master.derive("db"), master.0);
    }
}
