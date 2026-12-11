use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

use niix_app::i18n::{tr, trf};

const FILE: &str = "device.key";
const LABEL: &str = "NiiX device secret";
const ATTRIBUTE: (&str, &str) = ("application", "app.niix.NiiX");

pub fn device_secret(dir: &Path) -> Result<[u8; 32], String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| trf("The data folder can't be created: {problem}", &[("problem", &e.to_string())]))?;
    let file = dir.join(FILE);
    if let Ok(bytes) = std::fs::read(&file) {
        return <[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| tr("The device key file is damaged."));
    }
    let set_up = dir.join("vault").exists();
    let keyring =
        if std::env::var_os("NIIX_NO_KEYRING").is_some() { Err("disabled".to_owned()) } else { from_keyring(!set_up) };
    match keyring {
        Ok(Some(secret)) => Ok(secret),
        Ok(None) => Err(tr("NiiX's key is missing from your keyring, so its data can't be opened.")),
        Err(_) if set_up => {
            Err(tr("Your keyring can't be reached, and NiiX's key is in it. Unlock the keyring and start NiiX again."))
        }
        Err(_) => {
            let secret: [u8; 32] = niix_app::core::random::array()
                .map_err(|_| tr("This device can't make the random numbers NiiX needs."))?;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut out = options
                .open(&file)
                .map_err(|e| trf("The device key can't be saved: {problem}", &[("problem", &e.to_string())]))?;
            out.write_all(&secret)
                .and_then(|()| out.sync_all())
                .map_err(|e| trf("The device key can't be saved: {problem}", &[("problem", &e.to_string())]))?;
            Ok(secret)
        }
    }
}

pub fn in_file(dir: &Path) -> bool {
    dir.join(FILE).exists()
}

fn from_keyring(create: bool) -> Result<Option<[u8; 32]>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let keyring = oo7::Keyring::new().await.map_err(|e| e.to_string())?;
        keyring.unlock().await.map_err(|e| e.to_string())?;
        let attributes = HashMap::from([ATTRIBUTE]);
        let items = keyring.search_items(&attributes).await.map_err(|e| e.to_string())?;
        if let Some(item) = items.first() {
            let secret = item.secret().await.map_err(|e| e.to_string())?;
            return <[u8; 32]>::try_from(secret.as_bytes()).map(Some).map_err(|_| "damaged".to_owned());
        }
        if !create {
            return Ok(None);
        }
        let secret: [u8; 32] = niix_app::core::random::array().map_err(|e| e.to_string())?;
        keyring.create_item(LABEL, &attributes, secret.to_vec(), true).await.map_err(|e| e.to_string())?;
        Ok(Some(secret))
    })
}
