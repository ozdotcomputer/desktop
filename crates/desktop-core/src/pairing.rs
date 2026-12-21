//! The two pairing calls: mint a code at the gateway with the sign-in token,
//! then claim it at the runtime the gateway names.

use serde::{Deserialize, Serialize};
use url::Url;

use crate::http::{BadUrl, check_base_url, join};
use crate::oauth::AccessToken;

const MINT_PATH: &str = "/device/pairing-codes";
const CLAIM_PATH: &str = "/device-pairing/claim";

/// Why pairing stopped. `Display` is written for the person pairing.
#[derive(Debug, thiserror::Error)]
pub enum PairError {
    #[error(
        "Another device on this Oz already uses the host name \"{0}\". \
         Ask an admin to remove that device in Devices, or change this computer's host name, \
         then try again."
    )]
    HostnameTaken(String),
    #[error("The pairing code expired before it was used. Sign in again to get a new one.")]
    CodeExpired,
    #[error("The runtime expected a different host name for this code. Sign in again.")]
    HostnameMismatch,
    #[error("Too many pairing attempts. Try again in {} minutes.", retry_after_secs.div_ceil(60))]
    TooManyAttempts { retry_after_secs: u64 },
    #[error("Your sign-in expired. Sign in again.")]
    SignInExpired,
    #[error("This sign-in cannot pair devices: {0}")]
    NotAllowed(String),
    #[error("The server refused the request: {0}")]
    Rejected(String),
    #[error("{0}")]
    BadUrl(#[from] BadUrl),
    #[error("Could not reach the server: {0}")]
    Unreachable(String),
    #[error("The server's reply was not understood (HTTP {0}).")]
    BadReply(u16),
    #[error("Could not save the device token in the system keychain: {0}")]
    Keychain(String),
    #[error("Could not save the app settings: {0}")]
    Config(String),
}

/// A minted pairing code, from `POST /device/pairing-codes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingCode {
    pub code: String,
    pub expires_at: String,
    pub hostname: String,
    pub runtime_id: String,
    /// The runtime the device claims at and talks to from now on.
    pub device_base_url: String,
}

/// The device credential, from `POST /device-pairing/claim`.
#[derive(Clone, Deserialize)]
pub struct Claimed {
    /// An `ozd_` device token. Shown once.
    pub secret: String,
    pub runtime_id: String,
    pub hostname: String,
}

impl std::fmt::Debug for Claimed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Claimed")
            .field("secret", &"<redacted>")
            .field("runtime_id", &self.runtime_id)
            .field("hostname", &self.hostname)
            .finish()
    }
}

/// The `{ error, message }` keys a failed call may carry.
#[derive(Default, Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// Mints a one-time code for a device the signed-in member owns.
pub async fn mint_code(
    http: &reqwest::Client,
    gateway: &Url,
    token: &AccessToken,
    name: &str,
    hostname: &str,
) -> Result<PairingCode, PairError> {
    let res = http
        .post(join(gateway, MINT_PATH))
        .bearer_auth(token.secret())
        .json(&serde_json::json!({ "name": name, "hostname": hostname }))
        .send()
        .await
        .map_err(|e| PairError::Unreachable(e.without_url().to_string()))?;
    let status = res.status().as_u16();
    let raw = res
        .bytes()
        .await
        .map_err(|e| PairError::Unreachable(e.without_url().to_string()))?;
    if status == 200 || status == 201 {
        let minted: PairingCode =
            serde_json::from_slice(&raw).map_err(|_| PairError::BadReply(status))?;
        check_base_url(&minted.device_base_url)?;
        return Ok(minted);
    }
    let body: ErrorBody = serde_json::from_slice(&raw).unwrap_or_default();
    Err(match (status, body.error.as_deref()) {
        (409, Some("hostname_taken")) => PairError::HostnameTaken(hostname.to_owned()),
        (401, _) => PairError::SignInExpired,
        (403, Some("insufficient_scope")) => {
            PairError::NotAllowed("it was not granted device pairing".into())
        }
        (403, _) => PairError::NotAllowed(body.message.unwrap_or_else(|| "forbidden".into())),
        (400, _) => PairError::Rejected(body.message.unwrap_or_else(|| "bad request".into())),
        _ => PairError::BadReply(status),
    })
}

/// Redeems a code at the runtime and returns the device credential.
pub async fn claim(
    http: &reqwest::Client,
    device_base_url: &Url,
    code: &str,
    hostname: &str,
) -> Result<Claimed, PairError> {
    let res = http
        .post(join(device_base_url, CLAIM_PATH))
        .json(&serde_json::json!({ "code": code, "hostname": hostname }))
        .send()
        .await
        .map_err(|e| PairError::Unreachable(e.without_url().to_string()))?;
    let status = res.status().as_u16();
    let retry_after = res
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let raw = res
        .bytes()
        .await
        .map_err(|e| PairError::Unreachable(e.without_url().to_string()))?;
    if status == 200 {
        let claimed: Claimed =
            serde_json::from_slice(&raw).map_err(|_| PairError::BadReply(status))?;
        if claimed.secret.trim().is_empty() {
            return Err(PairError::BadReply(status));
        }
        return Ok(claimed);
    }
    let body: ErrorBody = serde_json::from_slice(&raw).unwrap_or_default();
    Err(match (status, body.error.as_deref()) {
        (404, _) | (_, Some("invalid_or_expired_code")) => PairError::CodeExpired,
        (403, Some("hostname_mismatch")) => PairError::HostnameMismatch,
        (409, Some("hostname_taken")) => PairError::HostnameTaken(hostname.to_owned()),
        (429, _) => PairError::TooManyAttempts {
            retry_after_secs: retry_after.unwrap_or(900),
        },
        (400, _) => PairError::Rejected(body.message.unwrap_or_else(|| "bad request".into())),
        _ => PairError::BadReply(status),
    })
}
