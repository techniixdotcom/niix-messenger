use data_encoding::BASE32_NOPAD;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use libsignal_protocol::IdentityKey;
use prost::Message as _;
use sha3::{Digest, Sha3_256};

use crate::account::AccountError;
use crate::db::{Database, DbError};
use crate::onion::OnionAddress;
use crate::proto::{DeviceEntry, DeviceList};

pub const MAX_LINKED_DEVICES: usize = 5;

const LIST_CONTEXT: &[u8] = b"niix-device-list-v1";
const ENDORSE_CONTEXT: &[u8] = b"niix-device-endorsement-v1";
const LINK_PREFIX: &str = "niix-link:";
const LINK_VERSION: u8 = 1;
const LINK_CHECK_LEN: usize = 4;
const IDENTITY_KEY_LEN: usize = 33;
pub const LINK_SECRET_LEN: usize = 16;

pub const SETTING_ACCOUNT: &str = "devices.account";
pub const SETTING_ACCOUNT_IDENTITY: &str = "devices.account_identity";
pub const SETTING_LIST: &str = "devices.list";
pub const SETTING_LINK_SECRET: &str = "devices.link_secret";
pub const SETTING_JOINED: &str = "devices.joined";
pub const SETTING_UNLINKED: &str = "devices.unlinked";
pub const SETTING_PENDING: &str = "devices.pending";

fn list_message(list: &DeviceList) -> Vec<u8> {
    let mut message =
        Vec::with_capacity(LIST_CONTEXT.len().saturating_add(48).saturating_add(list.devices.len().saturating_mul(96)));
    message.extend_from_slice(LIST_CONTEXT);
    message.extend_from_slice(&list.account);
    message.extend_from_slice(&list.revision.to_be_bytes());
    message.extend_from_slice(&u32::try_from(list.devices.len()).unwrap_or(u32::MAX).to_be_bytes());
    for device in &list.devices {
        message.extend_from_slice(&device.address);
        message.extend_from_slice(&device.endorsement);
    }
    message
}

fn endorse_message(account: &OnionAddress) -> Vec<u8> {
    let mut message = ENDORSE_CONTEXT.to_vec();
    message.extend_from_slice(account.public_key_bytes());
    message
}

fn verifies(key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let (Ok(key), Ok(signature)) = (<[u8; 32]>::try_from(key), <[u8; 64]>::try_from(signature)) else {
        return false;
    };
    let Ok(key) = VerifyingKey::from_bytes(&key) else { return false };
    key.verify_strict(message, &Signature::from_bytes(&signature)).is_ok()
}

pub fn endorse(device_key: &SigningKey, account: &OnionAddress) -> Vec<u8> {
    device_key.sign(&endorse_message(account)).to_bytes().to_vec()
}

pub fn sign_list(account_key: &SigningKey, revision: u64, devices: Vec<DeviceEntry>) -> DeviceList {
    let account = OnionAddress::from_public_key(&account_key.verifying_key());
    let mut list =
        DeviceList { account: account.public_key_bytes().to_vec(), revision, devices, signature: Vec::new() };
    list.signature = account_key.sign(&list_message(&list)).to_bytes().to_vec();
    list
}

#[derive(Debug, Clone, PartialEq)]
pub struct Verified {
    pub account: OnionAddress,
    pub revision: u64,
    pub devices: Vec<OnionAddress>,
    pub list: DeviceList,
}

// ---- Verified ----
impl Verified {
    pub fn check(list: &DeviceList) -> Option<Self> {
        let account = OnionAddress::from_public_key_bytes(&list.account).ok()?;
        if list.devices.len() > MAX_LINKED_DEVICES || !verifies(&list.account, &list_message(list), &list.signature) {
            return None;
        }
        let endorsed = endorse_message(&account);
        let mut devices = Vec::with_capacity(list.devices.len());
        for entry in &list.devices {
            let device = OnionAddress::from_public_key_bytes(&entry.address).ok()?;
            if device == account
                || devices.contains(&device)
                || !verifies(&entry.address, &endorsed, &entry.endorsement)
            {
                return None;
            }
            devices.push(device);
        }
        Some(Self { account, revision: list.revision, devices, list: list.clone() })
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        Self::check(&DeviceList::decode(bytes).ok()?)
    }

    pub fn includes(&self, device: &OnionAddress) -> bool {
        self.account == *device || self.devices.contains(device)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Main,
    Waiting,
    Linked,
    Unlinked,
}

#[derive(Debug, Clone)]
pub struct Me {
    pub device: OnionAddress,
    pub account: OnionAddress,
    pub list: Option<Verified>,
    pub standing: Standing,
}

// ---- Me ----
impl Me {
    pub fn load(db: &Database, device: OnionAddress) -> Result<Self, DbError> {
        let account = db
            .setting(SETTING_ACCOUNT)?
            .and_then(|a| OnionAddress::parse(&String::from_utf8_lossy(&a)).ok())
            .unwrap_or(device);
        let list = db.setting(SETTING_LIST)?.and_then(|l| Verified::decode(&l)).filter(|l| l.account == account);
        let standing = if db.setting(SETTING_LINK_SECRET)?.is_some() {
            Standing::Waiting
        } else if db.setting(SETTING_UNLINKED)?.is_some() {
            Standing::Unlinked
        } else if account == device {
            Standing::Main
        } else {
            Standing::Linked
        };
        Ok(Self { device, account, list, standing })
    }

    pub fn can_send(&self) -> bool {
        matches!(self.standing, Standing::Main | Standing::Linked)
    }

    pub fn others(&self) -> Vec<OnionAddress> {
        if !self.can_send() {
            return Vec::new();
        }
        let mut all = vec![self.account];
        if let Some(list) = &self.list {
            all.extend(list.devices.iter().copied());
        }
        all.retain(|d| *d != self.device);
        all
    }

    pub fn is_own(&self, sender: &OnionAddress) -> bool {
        *sender != self.device && self.others().contains(sender)
    }

    pub fn revision(&self) -> u64 {
        self.list.as_ref().map_or(0, |l| l.revision)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct LinkCode {
    pub address: OnionAddress,
    pub identity_key: IdentityKey,
    pub secret: [u8; LINK_SECRET_LEN],
}

// ---- LinkCode ----
impl LinkCode {
    pub fn parse(text: &str) -> Result<Self, AccountError> {
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
        let body = compact.strip_prefix(&LINK_PREFIX.to_ascii_uppercase()).unwrap_or(&compact);
        let raw = BASE32_NOPAD.decode(body.as_bytes()).map_err(|_| AccountError::BadCode)?;
        let (payload, check) =
            raw.split_at_checked(raw.len().saturating_sub(LINK_CHECK_LEN)).ok_or(AccountError::BadCode)?;
        if check != link_check(payload) {
            return Err(AccountError::BadCode);
        }
        let (version, rest) = payload.split_first().ok_or(AccountError::BadCode)?;
        if *version != LINK_VERSION {
            return Err(AccountError::NewerCode);
        }
        let (onion, rest) = rest.split_at_checked(32).ok_or(AccountError::BadCode)?;
        let (identity, secret) = rest.split_at_checked(IDENTITY_KEY_LEN).ok_or(AccountError::BadCode)?;
        Ok(Self {
            address: OnionAddress::from_public_key_bytes(onion).map_err(|_| AccountError::BadCode)?,
            identity_key: IdentityKey::decode(identity).map_err(|_| AccountError::BadCode)?,
            secret: secret.try_into().map_err(|_| AccountError::BadCode)?,
        })
    }
}

impl std::fmt::Display for LinkCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut raw = Vec::with_capacity(1 + 32 + IDENTITY_KEY_LEN + LINK_SECRET_LEN + LINK_CHECK_LEN);
        raw.push(LINK_VERSION);
        raw.extend_from_slice(self.address.public_key_bytes());
        raw.extend_from_slice(&self.identity_key.serialize());
        raw.extend_from_slice(&self.secret);
        let check = link_check(&raw);
        raw.extend_from_slice(&check);
        write!(f, "{LINK_PREFIX}{}", BASE32_NOPAD.encode(&raw).to_ascii_lowercase())
    }
}

impl std::fmt::Debug for LinkCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LinkCode({:?})", self.address)
    }
}

fn link_check(payload: &[u8]) -> [u8; LINK_CHECK_LEN] {
    let mut hasher = Sha3_256::new();
    hasher.update(b"niix-link-code-v1");
    hasher.update(payload);
    let digest = hasher.finalize();
    let mut out = [0u8; LINK_CHECK_LEN];
    out.copy_from_slice(digest.get(..LINK_CHECK_LEN).unwrap_or(&[0; LINK_CHECK_LEN]));
    out
}

pub fn start_waiting(db: &Database) -> Result<(), AccountError> {
    let secret: [u8; LINK_SECRET_LEN] = crate::random::array()?;
    db.set_setting(SETTING_LINK_SECRET, &secret)?;
    Ok(())
}

pub fn same_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ---- Tests ----
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::account::Account;

    fn key() -> SigningKey {
        SigningKey::from_bytes(&crate::random::array().unwrap())
    }

    fn entry(device: &SigningKey, account: &OnionAddress) -> DeviceEntry {
        DeviceEntry { address: device.verifying_key().to_bytes().to_vec(), endorsement: endorse(device, account) }
    }

    #[test]
    fn a_signed_list_checks_and_any_change_breaks_it() {
        let main = key();
        let account = OnionAddress::from_public_key(&main.verifying_key());
        let (laptop, phone) = (key(), key());
        let list = sign_list(&main, 3, vec![entry(&laptop, &account), entry(&phone, &account)]);
        let checked = Verified::check(&list).unwrap();
        assert_eq!(checked.account, account);
        assert_eq!(checked.devices.len(), 2);
        assert!(checked.includes(&account));
        assert!(Verified::decode(&list.encode_to_vec()).is_some());

        let mut changed = list.clone();
        changed.revision = 4;
        assert!(Verified::check(&changed).is_none(), "revision is signed");
        let mut changed = list.clone();
        changed.devices.pop();
        assert!(Verified::check(&changed).is_none(), "devices are signed");

        let other = key();
        let stolen = sign_list(&other, 1, vec![entry(&laptop, &account)]);
        assert!(Verified::check(&stolen).is_none());
        assert!(
            Verified::check(&sign_list(&main, 1, vec![entry(&laptop, &account), entry(&laptop, &account)])).is_none()
        );
        assert!(Verified::check(&sign_list(&main, 1, vec![entry(&main, &account)])).is_none());
        let many = (0..=MAX_LINKED_DEVICES).map(|_| entry(&key(), &account)).collect();
        assert!(Verified::check(&sign_list(&main, 1, many)).is_none());
    }

    #[test]
    fn a_link_code_round_trips_and_catches_typos() {
        let account = Account::generate().unwrap();
        let code = LinkCode {
            address: account.address(),
            identity_key: *account.identity().identity_key(),
            secret: crate::random::array().unwrap(),
        };
        let text = code.to_string();
        assert!(text.starts_with("niix-link:"));
        assert_eq!(LinkCode::parse(&text).unwrap(), code);
        assert_eq!(LinkCode::parse(&format!("  {}  ", text.to_uppercase())).unwrap(), code);
        let mut broken = text.clone().into_bytes();
        let last = broken.len() - 3;
        broken[last] = if broken[last] == b'a' { b'b' } else { b'a' };
        assert!(LinkCode::parse(&String::from_utf8(broken).unwrap()).is_err());
        assert!(LinkCode::parse(&account.contact_code().to_string()).is_err());
    }

    #[test]
    fn secrets_compare() {
        assert!(same_secret(b"abc", b"abc"));
        assert!(!same_secret(b"abc", b"abd"));
        assert!(!same_secret(b"abc", b"ab"));
    }
}
