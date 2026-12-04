//! WebSockets to Nostr relays, over Tor: for offline delivery.
//!
//! Each connection goes over a circuit of its own. `wss://` relays are checked against the
//! Mozilla roots; plain `ws://` is only ever used for an onion service, where Tor already
//! encrypts the connection end to end. No User-Agent, Origin or cookies are sent.

use std::time::Duration;

use arti_client::config::BoolOrAuto;
use arti_client::{IsolationToken, StreamPrefs};
use futures_util::{SinkExt, StreamExt};
use niix_core::nostr::RelayUrl;
use niix_core::transport::{RelayConnection, TransportError};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::TorTransport;

/// How long reaching a relay may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(90);
/// The largest message taken from a relay. Envelopes are at most 40 KiB; a relay sending more
/// is not one worth listening to.
const MAX_MESSAGE: usize = 256 * 1024;

/// A connection that may or may not be wrapped in TLS.
trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// A WebSocket to a relay.
pub struct TorRelay {
    socket: WebSocketStream<Box<dyn Io>>,
}

impl RelayConnection for TorRelay {
    async fn send(&mut self, text: String) -> Result<(), TransportError> {
        self.socket.send(Message::Text(text.into())).await.map_err(|_| TransportError::Closed)
    }

    async fn recv(&mut self) -> Option<String> {
        loop {
            match self.socket.next().await? {
                Ok(Message::Text(text)) => return Some(text.as_str().to_owned()),
                // Pings are answered by the library; anything else isn't the protocol.
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
                Ok(Message::Binary(_) | Message::Close(_)) | Err(_) => return None,
            }
        }
    }
}

impl TorTransport {
    /// Opens a WebSocket to a relay, over a circuit of its own.
    pub(crate) async fn open_relay(&self, url: &RelayUrl) -> Result<TorRelay, TransportError> {
        let mut prefs = StreamPrefs::new();
        prefs.set_isolation(IsolationToken::new());
        if url.is_onion() {
            prefs.connect_to_onion_services(BoolOrAuto::Explicit(true));
        }
        let stream = timeout(CONNECT_TIMEOUT, self.client.connect_with_prefs((url.host(), url.port()), &prefs))
            .await
            .map_err(|_| TransportError::Unreachable)?
            .map_err(|_| TransportError::Unreachable)?;
        let io: Box<dyn Io> = if url.tls() {
            let connector = crate::web::tls().map_err(|_| TransportError::Unreachable)?;
            let name = ServerName::try_from(url.host().to_owned()).map_err(|_| TransportError::Unreachable)?;
            let tls = timeout(CONNECT_TIMEOUT, connector.connect(name, stream))
                .await
                .map_err(|_| TransportError::Unreachable)?
                .map_err(|_| TransportError::Unreachable)?;
            Box::new(tls)
        } else if url.is_onion() {
            Box::new(stream)
        } else {
            // Never: relay addresses are checked when parsed. Refused here as well.
            return Err(TransportError::Unreachable);
        };
        let request = url.as_str().into_client_request().map_err(|_| TransportError::Unreachable)?;
        let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
        let (socket, _) =
            timeout(CONNECT_TIMEOUT, tokio_tungstenite::client_async_with_config(request, io, Some(config)))
                .await
                .map_err(|_| TransportError::Unreachable)?
                .map_err(|_| TransportError::Unreachable)?;
        Ok(TorRelay { socket })
    }
}
