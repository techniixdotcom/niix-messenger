//! The NiiX core: everything that is the same on every platform.
//!
//! The Linux and Android apps are thin shells over this crate. It owns the keys, the encrypted
//! database, the wire format and the transport, so both apps behave identically by construction.
//!
//! Layout:
//! - [`random`]: the one place randomness comes from.
//! - [`vault`]: the key hierarchy that protects everything at rest.
//! - [`blob`]: attachments, encrypted on disk.
//! - [`db`]: the encrypted database and its schema.
//! - [`account`]: who this device is, and the contact code it hands out.
//! - [`call`]: voice calls: their encryption and their sound.
//! - [`devices`]: one account on several devices: device lists and link codes.
//! - [`update`]: signed update notices.
//! - [`session`]: end-to-end encryption between two devices, on the Signal protocol.
//! - [`engine`]: sending and receiving: the part the apps talk to.
//! - [`onion`]: Tor v3 onion addresses, which are what a NiiX address is.
//! - [`proto`]: the messages two devices exchange.
//! - [`store`]: contacts, chats, messages and the outbox.
//! - [`wire`]: framing and padding of what travels between two devices.
//! - [`transport`]: how two devices reach each other, with an in-memory network for tests.

pub mod account;
pub mod backup;
pub mod blob;
pub mod call;
pub mod db;
pub mod devices;
pub mod diag;
pub mod engine;
pub mod locked;
pub mod nostr;
pub mod onion;
pub mod proto;
pub mod qr;
pub mod random;
pub mod ring;
pub mod session;
pub mod store;
pub mod transport;
pub mod update;
pub mod vault;
pub mod voice;
pub mod warp;
pub mod wire;
