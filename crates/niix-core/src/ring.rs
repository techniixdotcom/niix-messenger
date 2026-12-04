//! Ringing a locked device.
//!
//! While NiiX is locked its database, and with it the Signal sessions, is closed: a call offer
//! that arrives can't be read. So that a call can ring anyway, each device that allows calls with
//! a contact gives that contact's devices a *ring key* inside the Signal session
//! ([`crate::proto::CallPermission`]):
//!
//! ```text
//! ring key = HMAC-SHA256(this device's ring root, the contact's account address)
//! ```
//!
//! The ring root is 32 random bytes kept in the database; the ring keys of the contacts allowed
//! to call are also kept, without names or addresses, in the locked state (see
//! [`crate::locked`]). A caller sends a locked device a token:
//!
//! ```text
//! sent at (8, big-endian ms) ‖ nonce (16) ‖ HMAC-SHA256(ring key, "niix-ring-v1" ‖ device address ‖ sent at ‖ nonce)
//! ```
//!
//! A locked device rings if the time is within two minutes of its own, the nonce is new, and the
//! MAC matches one of its keys. It shows only that a call is coming in. A stolen ring key can make
//! that one device ring while its owner allows calls from the contact it was given to, and
//! nothing else: it opens nothing, and the call itself still needs the Signal session.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::onion::OnionAddress;
use crate::random;

const LABEL: &[u8] = b"niix-ring-v1";
const KEY_LABEL: &[u8] = b"niix-ring-key-v1";
/// The length of a token.
pub const TOKEN_LEN: usize = 8 + 16 + 32;
/// How far a token's time may be from the receiver's clock.
pub const MAX_SKEW_MS: u64 = 2 * 60 * 1000;

type HmacSha256 = Hmac<Sha256>;

fn mac(key: &[u8]) -> Option<HmacSha256> {
    <HmacSha256 as KeyInit>::new_from_slice(key).ok()
}

/// The key a device with ring root `root` gives the contact at `caller`.
pub fn ring_key(root: &[u8; 32], caller: &OnionAddress) -> Zeroizing<[u8; 32]> {
    let mut out = Zeroizing::new([0u8; 32]);
    if let Some(mut m) = mac(root) {
        m.update(KEY_LABEL);
        m.update(caller.public_key_bytes());
        out.copy_from_slice(&m.finalize().into_bytes());
    }
    out
}

fn tag(key: &[u8; 32], device: &OnionAddress, sent_at: &[u8], nonce: &[u8]) -> Option<[u8; 32]> {
    let mut m = mac(key)?;
    m.update(LABEL);
    m.update(device.public_key_bytes());
    m.update(sent_at);
    m.update(nonce);
    m.finalize().into_bytes().as_slice().try_into().ok()
}

/// A token ringing `device` with `key`, made at `now_ms`.
pub fn token(key: &[u8; 32], device: &OnionAddress, now_ms: u64) -> Option<Vec<u8>> {
    let nonce: [u8; 16] = random::array().ok()?;
    let sent_at = now_ms.to_be_bytes();
    let mac = tag(key, device, &sent_at, &nonce)?;
    let mut out = Vec::with_capacity(TOKEN_LEN);
    out.extend_from_slice(&sent_at);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&mac);
    Some(out)
}

/// Checks a token for `device` against `keys` at `now_ms`. Returns its nonce, for the caller to
/// refuse it if seen before.
pub fn check(keys: &[Zeroizing<[u8; 32]>], device: &OnionAddress, token: &[u8], now_ms: u64) -> Option<[u8; 16]> {
    if token.len() != TOKEN_LEN {
        return None;
    }
    let (sent_at, rest) = token.split_at_checked(8)?;
    let (nonce, given) = rest.split_at_checked(16)?;
    let at = u64::from_be_bytes(sent_at.try_into().ok()?);
    if at.abs_diff(now_ms) > MAX_SKEW_MS {
        return None;
    }
    let mut matched = false;
    for key in keys {
        if let Some(expected) = tag(key, device, sent_at, nonce) {
            matched |= bool::from(expected.as_slice().ct_eq(given));
        }
    }
    matched.then(|| nonce.try_into().ok()).flatten()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn address(seed: u8) -> OnionAddress {
        OnionAddress::from_public_key(&ed25519_dalek::SigningKey::from_bytes(&[seed; 32]).verifying_key())
    }

    #[test]
    fn a_token_rings_only_its_device_with_its_key_and_only_now() {
        let (device, other, caller) = (address(1), address(2), address(3));
        let key = ring_key(&[9; 32], &caller);
        assert_ne!(*key, *ring_key(&[9; 32], &other), "a key for each contact");
        let keys = vec![Zeroizing::new([5; 32]), key.clone()];
        let now = 1_700_000_000_000;
        let t = token(&key, &device, now).unwrap();
        assert!(check(&keys, &device, &t, now + 1000).is_some());
        assert!(check(&keys, &other, &t, now).is_none(), "bound to the device");
        assert!(check(&keys, &device, &t, now + MAX_SKEW_MS + 1).is_none(), "and to the time");
        assert!(check(&keys[..1], &device, &t, now).is_none(), "and to the key");
        let mut forged = t.clone();
        forged[30] ^= 1;
        assert!(check(&keys, &device, &forged, now).is_none());
        assert!(check(&keys, &device, &t[..20], now).is_none());
    }
}
