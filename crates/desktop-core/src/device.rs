//! Pairing this computer, loading the pairing on start, and forgetting it.

use crate::config::{ConfigStore, PairedDevice};
use crate::http::check_base_url;
use crate::oauth::SignedIn;
use crate::pairing::{PairError, claim, mint_code};
use crate::secrets::{SecretError, SecretStore};

/// A paired computer: where it talks and the token it talks with.
pub struct Paired {
    pub device: PairedDevice,
    pub token: String,
}

impl std::fmt::Debug for Paired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Paired")
            .field("device", &self.device)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl Paired {
    /// An `oz-sdk` client for the device wire.
    pub fn client(&self) -> Result<oz_sdk::Client, oz_sdk::Error> {
        oz_sdk::Client::new(&self.device.device_base_url, &self.token)
    }
}

/// Mints a code with the sign-in token, claims it, keeps the device token in
/// the keychain and the rest in the config file. Takes the sign-in by value:
/// the OAuth token is dropped when this returns, whatever the outcome.
pub async fn pair(
    http: &reqwest::Client,
    signed_in: SignedIn,
    name: &str,
    hostname: &str,
    secrets: &dyn SecretStore,
    config: &ConfigStore,
) -> Result<Paired, PairError> {
    let name = name.trim();
    let name = if name.is_empty() { hostname } else { name };
    let minted = mint_code(http, &signed_in.gateway, &signed_in.token, name, hostname).await?;
    drop(signed_in);
    let base = check_base_url(&minted.device_base_url)?;
    let claimed = claim(http, &base, &minted.code, hostname).await?;
    secrets
        .set(&claimed.secret)
        .map_err(|e| PairError::Keychain(e.0))?;
    let device = PairedDevice {
        device_base_url: base.as_str().trim_end_matches('/').to_owned(),
        runtime_id: claimed.runtime_id,
        hostname: claimed.hostname,
        name: name.to_owned(),
        device_id: None,
    };
    if let Err(e) = config.update(|c| c.device = Some(device.clone())) {
        // Without the config the token is unreachable; do not leave it behind.
        if let Err(cleanup) = secrets.delete() {
            log::warn!("device token left in keychain after a failed save: {cleanup}");
        }
        return Err(PairError::Config(e.to_string()));
    }
    Ok(Paired {
        device,
        token: claimed.secret,
    })
}

/// The pairing saved by an earlier run, when both the config and the keychain
/// still have their halves.
pub fn load(secrets: &dyn SecretStore, config: &ConfigStore) -> Result<Option<Paired>, LoadError> {
    let Some(device) = config
        .load()
        .map_err(|e| LoadError::Config(e.to_string()))?
        .device
    else {
        return Ok(None);
    };
    match secrets.get().map_err(LoadError::Keychain)? {
        Some(token) if !token.trim().is_empty() => Ok(Some(Paired { device, token })),
        _ => Ok(None),
    }
}

/// Forgets the pairing on this computer: the keychain token and the device
/// entry in the config. The runtime keeps listing the device until someone
/// removes it in Devices.
pub fn forget(secrets: &dyn SecretStore, config: &ConfigStore) -> Result<(), LoadError> {
    secrets.delete().map_err(LoadError::Keychain)?;
    config
        .update(|c| c.device = None)
        .map_err(|e| LoadError::Config(e.to_string()))?;
    Ok(())
}

/// Stores the device id the runtime reported, when it is new.
pub fn remember_device_id(config: &ConfigStore, device_id: &str) -> std::io::Result<()> {
    let current = config.load()?;
    if current.device.as_ref().and_then(|d| d.device_id.as_deref()) == Some(device_id) {
        return Ok(());
    }
    config
        .update(|c| {
            if let Some(device) = c.device.as_mut() {
                device.device_id = Some(device_id.to_owned());
            }
        })
        .map(|_| ())
}

/// Reading or clearing the saved pairing failed.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("Could not use the system keychain: {0}")]
    Keychain(SecretError),
    #[error("Could not read the app settings: {0}")]
    Config(String),
}
