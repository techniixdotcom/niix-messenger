//! Fetching a file from the web, over Tor: for update notices and updates, so checking for an
//! update tells nobody who, or where, is checking.

use std::sync::Arc;
use std::time::Duration;

use arti_client::{IsolationToken, StreamPrefs};
use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper::header::{HOST, LOCATION, USER_AGENT};
use hyper::{Request, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

use crate::TorTransport;

/// How many redirects are followed.
const MAX_REDIRECTS: u8 = 5;
/// How long reaching a server and getting its answer may take.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(90);
/// How long any one piece of a download may take to come.
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// Why a fetch failed.
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// Not an https address, or one on a host that isn't allowed.
    #[error("not an allowed address")]
    NotAllowed,
    /// The server couldn't be reached, or stopped answering.
    #[error("the server couldn't be reached over Tor")]
    Unreachable,
    /// The server answered with something other than the file.
    #[error("the server answered {0}")]
    Status(u16),
    /// More arrived than may.
    #[error("the file is larger than allowed")]
    TooLarge,
    /// Whatever was receiving the file gave up.
    #[error("{0}")]
    Sink(String),
}

pub(crate) fn tls() -> Result<TlsConnector, FetchError> {
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| FetchError::Unreachable)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

/// Checks a URL: https, on an allowed host, no credentials. Returns the host and the path.
fn allowed(url: &str, hosts: &[&str]) -> Result<(String, String), FetchError> {
    let uri: Uri = url.parse().map_err(|_| FetchError::NotAllowed)?;
    if uri.scheme_str() != Some("https") || uri.port_u16().is_some_and(|p| p != 443) {
        return Err(FetchError::NotAllowed);
    }
    let authority = uri.authority().ok_or(FetchError::NotAllowed)?;
    if authority.as_str().contains('@') {
        return Err(FetchError::NotAllowed);
    }
    let host = authority.host().to_ascii_lowercase();
    if !hosts.contains(&host.as_str()) {
        return Err(FetchError::NotAllowed);
    }
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    Ok((host, path))
}

impl TorTransport {
    /// Fetches an https file over Tor, handing it to `sink` piece by piece. Redirects are
    /// followed only to the hosts in `hosts`; more than `max_bytes` is refused. Each fetch goes
    /// over a circuit of its own, unlinked to anything else this device does.
    pub async fn fetch(
        &self,
        url: &str,
        hosts: &[&str],
        max_bytes: u64,
        sink: &mut (dyn FnMut(&[u8]) -> Result<(), String> + Send),
    ) -> Result<(), FetchError> {
        let mut prefs = StreamPrefs::new();
        prefs.set_isolation(IsolationToken::new());
        let prefs = &prefs;
        fetch_with(url, hosts, max_bytes, sink, |host: String| async move {
            self.client.connect_with_prefs((host.as_str(), 443), prefs).await.map_err(|_| FetchError::Unreachable)
        })
        .await
    }
}

/// Fetches an https file over an ordinary connection, not Tor: quicker, but whoever watches
/// this network, and the server, see that this device fetched it. Otherwise as
/// [`TorTransport::fetch`].
pub async fn fetch_direct(
    url: &str,
    hosts: &[&str],
    max_bytes: u64,
    sink: &mut (dyn FnMut(&[u8]) -> Result<(), String> + Send),
) -> Result<(), FetchError> {
    fetch_with(url, hosts, max_bytes, sink, |host: String| async move {
        tokio::net::TcpStream::connect((host.as_str(), 443)).await.map_err(|_| FetchError::Unreachable)
    })
    .await
}

async fn fetch_with<S, C, F>(
    url: &str,
    hosts: &[&str],
    max_bytes: u64,
    sink: &mut (dyn FnMut(&[u8]) -> Result<(), String> + Send),
    connect: C,
) -> Result<(), FetchError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    C: Fn(String) -> F,
    F: std::future::Future<Output = Result<S, FetchError>>,
{
    {
        let connector = tls()?;
        let mut current = url.to_owned();
        for _ in 0..=MAX_REDIRECTS {
            let (host, path) = allowed(&current, hosts)?;
            let stream =
                timeout(ANSWER_TIMEOUT, connect(host.clone())).await.map_err(|_| FetchError::Unreachable)??;
            let name = ServerName::try_from(host.clone()).map_err(|_| FetchError::NotAllowed)?;
            let tls = timeout(ANSWER_TIMEOUT, connector.connect(name, stream))
                .await
                .map_err(|_| FetchError::Unreachable)?
                .map_err(|_| FetchError::Unreachable)?;
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new(tls)).await.map_err(|_| FetchError::Unreachable)?;
            let driver = tokio::spawn(connection);
            let request = Request::get(path)
                .header(HOST, host.as_str())
                .header(USER_AGENT, "NiiX")
                .body(Empty::<Bytes>::new())
                .map_err(|_| FetchError::NotAllowed)?;
            let response = timeout(ANSWER_TIMEOUT, sender.send_request(request))
                .await
                .map_err(|_| FetchError::Unreachable)?
                .map_err(|_| FetchError::Unreachable)?;
            let status = response.status();
            if status.is_redirection() {
                let next = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|l| l.to_str().ok())
                    .ok_or(FetchError::Status(status.as_u16()))?;
                current = next.to_owned();
                driver.abort();
                continue;
            }
            if status != StatusCode::OK {
                driver.abort();
                return Err(FetchError::Status(status.as_u16()));
            }
            let mut body = response.into_body();
            let mut received = 0u64;
            loop {
                let frame = match timeout(READ_TIMEOUT, body.frame()).await {
                    Ok(Some(Ok(frame))) => frame,
                    Ok(None) => break,
                    Ok(Some(Err(_))) | Err(_) => {
                        driver.abort();
                        return Err(FetchError::Unreachable);
                    }
                };
                if let Ok(data) = frame.into_data() {
                    received = received.saturating_add(data.len() as u64);
                    if received > max_bytes {
                        driver.abort();
                        return Err(FetchError::TooLarge);
                    }
                    sink(&data).map_err(FetchError::Sink)?;
                }
            }
            driver.abort();
            return Ok(());
        }
        Err(FetchError::Unreachable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_on_listed_hosts_is_allowed() {
        let hosts = ["github.com", "objects.githubusercontent.com"];
        assert_eq!(
            allowed("https://github.com/a/b/releases/latest/download/x?y=1", &hosts).ok(),
            Some(("github.com".to_owned(), "/a/b/releases/latest/download/x?y=1".to_owned()))
        );
        assert!(allowed("https://GitHub.com/x", &hosts).is_ok(), "host names ignore case");
        assert!(allowed("http://github.com/x", &hosts).is_err());
        assert!(allowed("https://evil.example/x", &hosts).is_err());
        assert!(allowed("https://github.com.evil.example/x", &hosts).is_err());
        assert!(allowed("https://user:pw@github.com/x", &hosts).is_err());
        assert!(allowed("https://github.com:8443/x", &hosts).is_err());
        assert!(allowed("not a url", &hosts).is_err());
    }
}
