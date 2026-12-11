use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arti_client::config::{BoolOrAuto, TorClientConfigBuilder};
use arti_client::{DataStream, StreamPrefs, TorClient};
use futures_util::StreamExt;
use niix_core::nostr::RelayUrl;
use niix_core::onion::OnionAddress;
use niix_core::transport::{Transport, TransportError};
use tokio::sync::{Mutex, mpsc};
use tor_cell::relaycell::msg::{Connected, End};
use tor_config::ExplicitOrAuto;
use tor_hscrypto::pk::HsIdKeypair;
use tor_hsservice::config::OnionServiceConfigBuilder;
use tor_hsservice::{HsNickname, RunningOnionService, handle_rend_requests};
use tor_keymgr::config::ArtiKeystoreKind;
use tor_llcrypto::pk::ed25519;
use tor_proto::stream::IncomingStreamRequest;
use tor_rtcompat::PreferredRuntime;

mod relay;
mod web;
pub use relay::TorRelay;
pub use web::{FetchError, fetch_direct};

pub const PORT: u16 = 9111;
const NICKNAME: &str = "niix";
const BACKLOG: usize = 32;
const STATE_WAIT: Duration = Duration::from_secs(5);
const REMOVE_TRIES: u8 = 30;
const REMOVE_PAUSE: Duration = Duration::from_millis(100);
const SERVICE_STATE_DIR: &str = "hss";

#[derive(Debug, thiserror::Error)]
pub enum TorError {
    #[error("the Tor data directory can't be prepared: {0}")]
    Directory(std::io::Error),
    #[error("Tor could not be configured: {0}")]
    Config(String),
    #[error("Tor could not be started: {0}")]
    Start(String),
    #[error("the onion service did not come up at this account's address")]
    AddressMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub percent: u8,
    pub ready: bool,
}

pub struct TorTransport {
    client: Arc<TorClient<PreferredRuntime>>,
    address: OnionAddress,
    incoming: Mutex<mpsc::Receiver<DataStream>>,
    _service: Arc<RunningOnionService>,
    tasks: [tokio::task::JoinHandle<()>; 2],
}

// ---- TorTransport ----
impl Drop for TorTransport {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl TorTransport {
    pub async fn start(state_dir: &Path, cache_dir: &Path, onion_seed: &[u8; 32]) -> Result<Self, TorError> {
        let key = ed25519::Keypair::from_bytes(onion_seed);
        let expected = OnionAddress::from_public_key_bytes(key.verifying_key().as_bytes())
            .map_err(|_| TorError::AddressMismatch)?;
        prepare_directories(state_dir, cache_dir)?;
        let _ = rustls::crypto::ring::default_provider().install_default();

        let mut config = TorClientConfigBuilder::from_directories(state_dir, cache_dir);
        config.storage().keystore().primary().kind(ExplicitOrAuto::Explicit(ArtiKeystoreKind::Ephemeral));
        if let Some(own) = shared_parent(state_dir, cache_dir) {
            config.storage().permissions().ignore_prefix(own);
        }
        config.address_filter().allow_onion_addrs(true);
        let config = config.build().map_err(|e| TorError::Config(e.to_string()))?;

        let client = TorClient::builder()
            .config(config)
            .local_resource_timeout(STATE_WAIT)
            .create_unbootstrapped_async()
            .await
            .map_err(|e| TorError::Start(e.to_string()))?;
        remove_tor_directory(&state_dir.join(SERVICE_STATE_DIR)).map_err(TorError::Directory)?;

        let nickname: HsNickname = NICKNAME.parse().map_err(|_| TorError::Config("nickname".into()))?;
        let service_config = OnionServiceConfigBuilder::default()
            .nickname(nickname)
            .build()
            .map_err(|e| TorError::Config(e.to_string()))?;
        let keypair = HsIdKeypair::from(ed25519::ExpandedKeypair::from(&key));
        let (service, requests) = client
            .launch_onion_service_with_hsid(service_config, keypair)
            .map_err(|e| TorError::Start(e.to_string()))?
            .ok_or_else(|| TorError::Start("the onion service is disabled".into()))?;

        let actual = service.onion_address().ok_or(TorError::AddressMismatch)?;
        let actual: &[u8; 32] = actual.as_ref();
        if actual != expected.public_key_bytes() {
            return Err(TorError::AddressMismatch);
        }

        let (tx, rx) = mpsc::channel(BACKLOG);
        let serving = tokio::spawn(async move {
            let mut streams = Box::pin(handle_rend_requests(requests));
            while let Some(request) = streams.next().await {
                let wanted =
                    matches!(request.request(), IncomingStreamRequest::Begin(begin) if begin.port().get() == PORT);
                if !wanted {
                    let _ = request.reject(End::new_misc()).await;
                    continue;
                }
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Ok(stream) = request.accept(Connected::new_empty()).await {
                        let _ = tx.send(stream).await;
                    }
                });
            }
        });

        let bootstrapping = Arc::clone(&client);
        let connecting = tokio::spawn(async move {
            let _ = bootstrapping.bootstrap().await;
        });

        Ok(Self {
            client,
            address: expected,
            incoming: Mutex::new(rx),
            _service: service,
            tasks: [serving, connecting],
        })
    }

    pub fn progress(&self) -> Progress {
        let status = self.client.bootstrap_status();
        let percent = (status.as_frac().clamp(0.0, 1.0) * 100.0).round();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let percent = percent as u8;
        Progress { percent, ready: status.ready_for_traffic() }
    }
}

fn shared_parent(state_dir: &Path, cache_dir: &Path) -> Option<PathBuf> {
    let parent = state_dir.parent()?;
    (cache_dir.parent() == Some(parent) && !parent.as_os_str().is_empty()).then(|| parent.to_path_buf())
}

fn prepare_directories(state_dir: &Path, cache_dir: &Path) -> Result<(), TorError> {
    for dir in [state_dir, cache_dir] {
        std::fs::create_dir_all(dir).map_err(TorError::Directory)?;
        restrict(dir)?;
    }
    Ok(())
}

pub fn remove_tor_directory(dir: &Path) -> std::io::Result<()> {
    let mut tries = 0u8;
    loop {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) if tries >= REMOVE_TRIES => return Err(e),
            Err(_) => {
                tries = tries.saturating_add(1);
                std::thread::sleep(REMOVE_PAUSE);
            }
        }
    }
}

#[cfg(unix)]
fn restrict(dir: &Path) -> Result<(), TorError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(TorError::Directory)
}

#[cfg(not(unix))]
fn restrict(_dir: &Path) -> Result<(), TorError> {
    Ok(())
}

// ---- TorTransport ----
impl Transport for TorTransport {
    type Stream = DataStream;

    fn address(&self) -> OnionAddress {
        self.address
    }

    async fn connect(&self, to: OnionAddress) -> Result<DataStream, TransportError> {
        let mut prefs = StreamPrefs::new();
        prefs.connect_to_onion_services(BoolOrAuto::Explicit(true));
        self.client.connect_with_prefs((to.to_string(), PORT), &prefs).await.map_err(|_| TransportError::Unreachable)
    }

    async fn accept(&self) -> Result<DataStream, TransportError> {
        self.incoming.lock().await.recv().await.ok_or(TransportError::Closed)
    }

    type Relay = TorRelay;

    async fn relay(&self, url: &RelayUrl) -> Result<TorRelay, TransportError> {
        self.open_relay(url).await
    }
}

// ---- Tests ----
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn starts_below_a_folder_others_can_write() {
        use std::os::unix::fs::PermissionsExt;
        let outer = tempfile::tempdir().unwrap();
        let shared = outer.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        let tor = shared.join("app").join("tor");
        let account = niix_core::account::Account::generate().unwrap();
        let transport =
            TorTransport::start(&tor.join("state"), &tor.join("cache"), &account.onion_key().to_bytes()).await.unwrap();
        assert_eq!(transport.address(), account.address());
        drop(transport);
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_service_comes_up_at_the_accounts_address_every_start() {
        let dir = tempfile::tempdir().unwrap();
        let (state, cache) = (dir.path().join("state"), dir.path().join("cache"));
        let account = niix_core::account::Account::generate().unwrap();
        let seed = account.onion_key().to_bytes();

        for _ in 0..2 {
            let transport = TorTransport::start(&state, &cache, &seed).await.unwrap();
            assert_eq!(transport.address(), account.address());
            assert!(!transport.progress().ready);
            std::fs::create_dir_all(state.join(SERVICE_STATE_DIR).join(NICKNAME)).unwrap();
            std::fs::write(state.join(SERVICE_STATE_DIR).join(NICKNAME).join("ipts.json"), b"{}").unwrap();
            drop(transport);
        }
        let secret = seed;
        let mut stack = vec![dir.path().to_path_buf()];
        while let Some(path) = stack.pop() {
            for entry in std::fs::read_dir(&path).unwrap() {
                let entry = entry.unwrap().path();
                if entry.is_dir() {
                    stack.push(entry);
                } else if let Ok(bytes) = std::fs::read(&entry) {
                    assert!(!bytes.windows(32).any(|w| w == secret), "onion key found in {entry:?}");
                }
            }
        }
    }
}
