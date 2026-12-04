//! Updates, for the Flatpak.
//!
//! Flatpak fetches updates from NiiX's repository and checks the repository's signature
//! itself; nothing here downloads or trusts anything. The app only watches for a newer version
//! through the Flatpak portal, offers it, has the portal install it, and restarts into it, so
//! nobody has to uninstall and reinstall.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::path::Path;

use ashpd::flatpak::update_monitor::{UpdateOptions, UpdateStatus};
use ashpd::flatpak::{CreateUpdateMonitorOptions, Flatpak, SpawnFlags, SpawnOptions};
use futures_util::StreamExt;
use niix_app::i18n::tr;

/// What the window hears about updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// A newer version is ready to install.
    Available,
    /// Installing, this far along (percent).
    Installing(u32),
    /// Installed: restarting runs it.
    Installed,
    /// Installing failed.
    Failed(String),
}

/// True when running as a Flatpak: only then can the app update itself.
pub fn in_flatpak() -> bool {
    Path::new("/.flatpak-info").exists()
}

/// Watches for updates, until the returned sender is dropped. Sending on it installs the update
/// found. News arrives on `news`.
pub fn watch(runtime: &tokio::runtime::Handle, news: async_channel::Sender<News>) -> async_channel::Sender<()> {
    let (install, wanted) = async_channel::bounded::<()>(1);
    runtime.spawn(async move {
        let Ok(portal) = Flatpak::new().await else { return };
        let Ok(monitor) = portal.create_update_monitor(CreateUpdateMonitorOptions::default()).await else { return };
        let (Ok(available), Ok(progress)) =
            (monitor.receive_update_available().await, monitor.receive_progress().await)
        else {
            return;
        };
        tokio::pin!(available);
        tokio::pin!(progress);
        loop {
            tokio::select! {
                found = available.next() => {
                    if found.is_none() || news.send(News::Available).await.is_err() {
                        break;
                    }
                }
                step = progress.next() => {
                    let Some(step) = step else { break };
                    let said = match step.status() {
                        Some(UpdateStatus::Done) => News::Installed,
                        Some(UpdateStatus::Failed) => {
                            News::Failed(step.error_message().map_or_else(|| tr("The update couldn't be installed."), str::to_owned))
                        }
                        Some(UpdateStatus::Running) => News::Installing(step.progress().unwrap_or(0).min(100)),
                        Some(UpdateStatus::Empty) | None => continue,
                    };
                    if news.send(said).await.is_err() {
                        break;
                    }
                }
                request = wanted.recv() => {
                    if request.is_err() {
                        break;
                    }
                    if let Err(problem) = monitor.update(None, UpdateOptions::default()).await {
                        let _ = news.send(News::Failed(problem.to_string())).await;
                    }
                }
            }
        }
        let _ = monitor.close().await;
    });
    install
}

/// Starts the newly installed version a moment after this one has gone, so the new one isn't
/// handed back to this one as a second window. The caller quits right after.
pub async fn restart_into_latest() -> Result<(), String> {
    let portal = Flatpak::new().await.map_err(|e| e.to_string())?;
    let argv = ["/bin/sh", "-c", "sleep 2; exec niix"];
    portal
        .spawn(
            "/",
            &argv,
            HashMap::<u32, OwnedFd>::new(),
            HashMap::new(),
            SpawnFlags::LATEST_VERSION,
            SpawnOptions::default(),
        )
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}
