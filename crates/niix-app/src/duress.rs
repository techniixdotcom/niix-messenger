//! The duress passcode.
//!
//! A second passcode that, entered instead of the real one, erases everything and opens a new
//! account under a name chosen beforehand, protected by that same passcode: to whoever forced
//! it, NiiX simply opened. The file for it always exists, holding a random passcode when none
//! is set, so its presence says nothing. It is the vault format (the passcode stretched with
//! Argon2id and bound to the device secret), followed by the decoy name sealed with a key from
//! that vault. Wrong passcodes are slowed down before the duress passcode is checked, so it is
//! no way around the wait.

use std::path::Path;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use niix_core::vault::{DEVICE_SECRET_LEN, KdfParams, Vault};
use zeroize::Zeroizing;

use crate::AppError;

/// The file, in the data directory.
pub const DURESS_FILE: &str = "duress";
const MAGIC: &[u8; 4] = b"NXD1";
const NAME_LABEL: &str = "duress-name";

fn seal_name(
    vault: &Vault,
    passcode: &str,
    device_secret: &[u8; DEVICE_SECRET_LEN],
    name: &str,
) -> Result<Vec<u8>, AppError> {
    let master = vault.unlock(Some(passcode), device_secret)?;
    let cipher = XChaCha20Poly1305::new_from_slice(master.derive(NAME_LABEL).as_ref())
        .map_err(|_| AppError::Damaged("duress".into()))?;
    let nonce: [u8; 24] = niix_core::random::array().map_err(|_| AppError::Damaged("randomness".into()))?;
    let sealed = cipher
        .encrypt(&XNonce::from(nonce), Payload { msg: name.as_bytes(), aad: MAGIC })
        .map_err(|_| AppError::Damaged("duress".into()))?;
    let vault_bytes = vault.to_bytes();
    let len = u32::try_from(vault_bytes.len()).map_err(|_| AppError::Damaged("duress".into()))?;
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&vault_bytes);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// Sets the duress passcode and the decoy account's name.
pub fn set(
    dir: &Path,
    passcode: &str,
    decoy_name: &str,
    device_secret: &[u8; DEVICE_SECRET_LEN],
    kdf: KdfParams,
) -> Result<(), AppError> {
    let (vault, _) = Vault::create(Some(passcode), device_secret, kdf)?;
    let bytes = seal_name(&vault, passcode, device_secret, decoy_name)?;
    Ok(crate::write_private(&dir.join(DURESS_FILE), &bytes)?)
}

/// Writes a file that no passcode anyone knows opens: no duress passcode, and nothing to say so.
pub fn clear(dir: &Path, device_secret: &[u8; DEVICE_SECRET_LEN], kdf: KdfParams) -> Result<(), AppError> {
    let random: [u8; 24] = niix_core::random::array().map_err(|_| AppError::Damaged("randomness".into()))?;
    let passcode = Zeroizing::new(data_encoding::BASE32_NOPAD.encode(&random));
    let name = data_encoding::BASE32_NOPAD.encode(&random[..8]);
    set(dir, &passcode, &name, device_secret, kdf)
}

/// The decoy name, if `entered` is the duress passcode.
pub fn check(dir: &Path, entered: &str, device_secret: &[u8; DEVICE_SECRET_LEN]) -> Option<String> {
    let bytes = std::fs::read(dir.join(DURESS_FILE)).ok()?;
    let rest = bytes.strip_prefix(MAGIC.as_slice())?;
    let (len, rest) = rest.split_at_checked(4)?;
    let len = usize::try_from(u32::from_be_bytes(len.try_into().ok()?)).ok()?;
    let (vault, rest) = rest.split_at_checked(len)?;
    let (nonce, sealed) = rest.split_at_checked(24)?;
    let vault = Vault::from_bytes(vault).ok()?;
    let master = vault.unlock(Some(entered), device_secret).ok()?;
    let cipher = XChaCha20Poly1305::new_from_slice(master.derive(NAME_LABEL).as_ref()).ok()?;
    let nonce: [u8; 24] = nonce.try_into().ok()?;
    let name = cipher.decrypt(&XNonce::from(nonce), Payload { msg: sealed, aad: MAGIC }).ok()?;
    String::from_utf8(name).ok()
}
