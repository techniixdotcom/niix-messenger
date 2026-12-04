//! How two devices reach each other.
//!
//! Everything above this module talks to a [`Transport`]: something that has an onion address,
//! can open a connection to another one, and hands over connections others open to it. The real
//! implementation is Tor; [`MemoryNetwork`] is a whole network inside one process, so the rest
//! of the core is tested end to end without touching the Internet.
//!
//! Like an onion service, a transport never learns who is calling: an accepted connection comes
//! with no address. Who is on the other end is established by the encrypted handshake above.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::io::{AsyncRead, AsyncWrite, DuplexStream};
use tokio::sync::mpsc;

use crate::nostr::{MemoryRelays, MemorySocket, RelayUrl};
use crate::onion::OnionAddress;

/// What can go wrong reaching another device.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TransportError {
    /// Nothing answers at that address right now. The usual case: the other device is offline.
    #[error("the other device can't be reached")]
    Unreachable,
    /// This transport has been shut down.
    #[error("the transport is closed")]
    Closed,
}

/// A way to reach other devices and be reached by them.
pub trait Transport: Send + Sync + 'static {
    /// A two-way connection.
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    /// The address others reach this device at.
    fn address(&self) -> OnionAddress;

    /// Opens a connection to `to`.
    fn connect(&self, to: OnionAddress) -> impl Future<Output = Result<Self::Stream, TransportError>> + Send;

    /// Waits for the next connection someone opens to this device.
    fn accept(&self) -> impl Future<Output = Result<Self::Stream, TransportError>> + Send;

    /// A WebSocket to a Nostr relay, carrying text frames.
    type Relay: RelayConnection;

    /// Opens a WebSocket to a Nostr relay, unlinked to anything else this device does: over Tor,
    /// on a circuit of its own.
    fn relay(&self, url: &RelayUrl) -> impl Future<Output = Result<Self::Relay, TransportError>> + Send;
}

/// A WebSocket to a Nostr relay.
pub trait RelayConnection: Send + 'static {
    /// Sends a text frame.
    fn send(&mut self, text: String) -> impl Future<Output = Result<(), TransportError>> + Send;

    /// The next text frame; `None` once the connection has closed.
    fn recv(&mut self) -> impl Future<Output = Option<String>> + Send;
}

const PIPE_BYTES: usize = 64 * 1024;
const BACKLOG: usize = 32;

/// A network inside one process, for tests.
#[derive(Debug, Clone, Default)]
pub struct MemoryNetwork {
    listeners: Arc<Mutex<HashMap<OnionAddress, mpsc::Sender<DuplexStream>>>>,
    offline: Arc<Mutex<HashSet<OnionAddress>>>,
    relays: MemoryRelays,
}

impl MemoryNetwork {
    /// An empty network.
    pub fn new() -> Self {
        Self::default()
    }

    /// Puts a device on the network at `address`, online, replacing any earlier device there.
    pub fn join(&self, address: OnionAddress) -> MemoryTransport {
        let (tx, rx) = mpsc::channel(BACKLOG);
        self.lock().insert(address, tx);
        self.set_offline(&address, false);
        MemoryTransport { address, network: self.clone(), incoming: tokio::sync::Mutex::new(rx) }
    }

    /// Takes the device at `address` offline, or brings it back. While offline nobody can reach
    /// it; it can still call out.
    pub fn set_offline(&self, address: &OnionAddress, offline: bool) {
        let mut set = self.offline.lock().unwrap_or_else(PoisonError::into_inner);
        if offline {
            set.insert(*address);
        } else {
            set.remove(address);
        }
    }

    /// The network's Nostr relays: every address is one, made when first used.
    pub fn relays(&self) -> &MemoryRelays {
        &self.relays
    }

    fn is_offline(&self, address: &OnionAddress) -> bool {
        self.offline.lock().unwrap_or_else(PoisonError::into_inner).contains(address)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<OnionAddress, mpsc::Sender<DuplexStream>>> {
        // The map is only ever inserted into or removed from; a panic elsewhere can't leave it
        // half-updated, so a poisoned lock is still safe to use.
        self.listeners.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One device on a [`MemoryNetwork`].
#[derive(Debug)]
pub struct MemoryTransport {
    address: OnionAddress,
    network: MemoryNetwork,
    incoming: tokio::sync::Mutex<mpsc::Receiver<DuplexStream>>,
}

impl Transport for MemoryTransport {
    type Stream = DuplexStream;

    fn address(&self) -> OnionAddress {
        self.address
    }

    async fn connect(&self, to: OnionAddress) -> Result<DuplexStream, TransportError> {
        if self.network.is_offline(&to) {
            return Err(TransportError::Unreachable);
        }
        let listener = self.network.lock().get(&to).cloned().ok_or(TransportError::Unreachable)?;
        let (ours, theirs) = tokio::io::duplex(PIPE_BYTES);
        listener.send(theirs).await.map_err(|_| TransportError::Unreachable)?;
        Ok(ours)
    }

    async fn accept(&self) -> Result<DuplexStream, TransportError> {
        self.incoming.lock().await.recv().await.ok_or(TransportError::Closed)
    }

    type Relay = MemorySocket;

    async fn relay(&self, url: &RelayUrl) -> Result<MemorySocket, TransportError> {
        Ok(self.network.relays.connect(url.as_str()))
    }
}

impl RelayConnection for MemorySocket {
    async fn send(&mut self, text: String) -> Result<(), TransportError> {
        if MemorySocket::send(self, text) { Ok(()) } else { Err(TransportError::Closed) }
    }

    async fn recv(&mut self) -> Option<String> {
        MemorySocket::recv(self).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::wire::{read_frame, write_frame};

    fn address(seed: u8) -> OnionAddress {
        let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]).verifying_key();
        OnionAddress::from_public_key(&key)
    }

    #[tokio::test]
    async fn two_devices_exchange_frames_both_ways() {
        let network = MemoryNetwork::new();
        let alice = network.join(address(1));
        let bob = network.join(address(2));

        let server = tokio::spawn(async move {
            let mut stream = bob.accept().await.unwrap();
            let got = read_frame(&mut stream).await.unwrap();
            write_frame(&mut stream, b"pong").await.unwrap();
            got
        });
        let mut stream = alice.connect(address(2)).await.unwrap();
        write_frame(&mut stream, b"ping").await.unwrap();
        assert_eq!(read_frame(&mut stream).await.unwrap(), b"pong");
        assert_eq!(server.await.unwrap(), b"ping");
    }

    #[tokio::test]
    async fn offline_devices_are_unreachable_until_they_return() {
        let network = MemoryNetwork::new();
        let alice = network.join(address(1));
        assert_eq!(alice.connect(address(2)).await.err(), Some(TransportError::Unreachable));

        let bob = network.join(address(2));
        assert!(alice.connect(address(2)).await.is_ok());
        network.set_offline(&address(2), true);
        assert_eq!(alice.connect(address(2)).await.err(), Some(TransportError::Unreachable));
        // Going offline doesn't stop a device calling out.
        assert!(bob.connect(address(1)).await.is_ok());

        network.set_offline(&address(2), false);
        let dial = tokio::spawn(async move { alice.connect(address(2)).await.map(|_| ()) });
        assert!(bob.accept().await.is_ok());
        assert_eq!(dial.await.unwrap(), Ok(()));
    }
}
