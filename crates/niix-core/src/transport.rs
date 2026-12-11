use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::io::{AsyncRead, AsyncWrite, DuplexStream};
use tokio::sync::mpsc;

use crate::nostr::{MemoryRelays, MemorySocket, RelayUrl};
use crate::onion::OnionAddress;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TransportError {
    #[error("the other device can't be reached")]
    Unreachable,
    #[error("the transport is closed")]
    Closed,
}

pub trait Transport: Send + Sync + 'static {
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    fn address(&self) -> OnionAddress;

    fn connect(&self, to: OnionAddress) -> impl Future<Output = Result<Self::Stream, TransportError>> + Send;

    fn accept(&self) -> impl Future<Output = Result<Self::Stream, TransportError>> + Send;

    type Relay: RelayConnection;

    fn relay(&self, url: &RelayUrl) -> impl Future<Output = Result<Self::Relay, TransportError>> + Send;
}

pub trait RelayConnection: Send + 'static {
    fn send(&mut self, text: String) -> impl Future<Output = Result<(), TransportError>> + Send;

    fn recv(&mut self) -> impl Future<Output = Option<String>> + Send;
}

const PIPE_BYTES: usize = 64 * 1024;
const BACKLOG: usize = 32;

#[derive(Debug, Clone, Default)]
pub struct MemoryNetwork {
    listeners: Arc<Mutex<HashMap<OnionAddress, mpsc::Sender<DuplexStream>>>>,
    offline: Arc<Mutex<HashSet<OnionAddress>>>,
    relays: MemoryRelays,
}

// ---- MemoryNetwork ----
impl MemoryNetwork {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn join(&self, address: OnionAddress) -> MemoryTransport {
        let (tx, rx) = mpsc::channel(BACKLOG);
        self.lock().insert(address, tx);
        self.set_offline(&address, false);
        MemoryTransport { address, network: self.clone(), incoming: tokio::sync::Mutex::new(rx) }
    }

    pub fn set_offline(&self, address: &OnionAddress, offline: bool) {
        let mut set = self.offline.lock().unwrap_or_else(PoisonError::into_inner);
        if offline {
            set.insert(*address);
        } else {
            set.remove(address);
        }
    }

    pub fn relays(&self) -> &MemoryRelays {
        &self.relays
    }

    fn is_offline(&self, address: &OnionAddress) -> bool {
        self.offline.lock().unwrap_or_else(PoisonError::into_inner).contains(address)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<OnionAddress, mpsc::Sender<DuplexStream>>> {
        self.listeners.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug)]
pub struct MemoryTransport {
    address: OnionAddress,
    network: MemoryNetwork,
    incoming: tokio::sync::Mutex<mpsc::Receiver<DuplexStream>>,
}

// ---- MemoryTransport ----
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

// ---- MemorySocket ----
impl RelayConnection for MemorySocket {
    async fn send(&mut self, text: String) -> Result<(), TransportError> {
        if MemorySocket::send(self, text) { Ok(()) } else { Err(TransportError::Closed) }
    }

    async fn recv(&mut self) -> Option<String> {
        MemorySocket::recv(self).await
    }
}

// ---- Tests ----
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
        assert!(bob.connect(address(1)).await.is_ok());

        network.set_offline(&address(2), false);
        let dial = tokio::spawn(async move { alice.connect(address(2)).await.map(|_| ()) });
        assert!(bob.accept().await.is_ok());
        assert_eq!(dial.await.unwrap(), Ok(()));
    }
}
