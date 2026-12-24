//! Oz Desktop without the UI: sign-in, pairing, the keychain, the config
//! file and the heartbeat. The GPUI app in `crates/desktop` drives these.
//!
//! The flow, in order:
//!
//! 1. [`oauth::sign_in`]: OAuth 2.1 authorization code with PKCE against the
//!    gateway, as a public client, with the redirect caught on a loopback
//!    listener. The only scope asked for is `device.pair`.
//! 2. [`device::pair`]: mint a pairing code at the gateway with that token,
//!    claim it at the runtime's `device_base_url`, keep the device token in the
//!    OS keychain and drop the OAuth token.
//! 3. [`heartbeat::beat`]: `PUT /v1/device/heartbeat` through `oz-sdk`. A 401
//!    means the device was removed.
//!
//! Recording: [`recorder::Recorder`] captures the `mic` and `system` streams
//! ([`capture`]) as 16 kHz mono Ogg Opus ([`audio`]) into the on-disk
//! [`spool`]. [`upload`] sends the spool's queue to `POST /v1/audio`.

pub mod audio;
pub mod capture;
pub mod config;
pub mod device;
pub mod disk;
pub mod heartbeat;
pub mod http;
pub mod oauth;
pub mod pairing;
pub mod pkce;
pub mod recorder;
pub mod secrets;
pub mod spool;
pub mod stream;
pub mod time;
pub mod upload;

/// This app's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Sent on every request this crate makes. It names the app and nothing else.
pub const USER_AGENT: &str = concat!("desktop/", env!("CARGO_PKG_VERSION"));

/// The official gateway URL, prefilled on the server step. Left empty until
/// the owners publish one; set `OZ_DESKTOP_SERVER_URL` to prefill your own.
pub const OFFICIAL_SERVER_URL: &str = "";

/// Environment variable that overrides [`OFFICIAL_SERVER_URL`].
pub const SERVER_URL_ENV: &str = "OZ_DESKTOP_SERVER_URL";

/// The gateway URL to prefill: the environment override, else the official
/// one. Empty when neither is set.
pub fn default_server_url() -> String {
    std::env::var(SERVER_URL_ENV)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| OFFICIAL_SERVER_URL.to_owned())
}

/// This computer's host name, which the runtime uses as the device's
/// identity. Falls back to `computer` when the OS gives none.
pub fn hostname() -> String {
    let name = gethostname::gethostname()
        .to_string_lossy()
        .trim()
        .to_owned();
    if name.is_empty() {
        "computer".to_owned()
    } else {
        name
    }
}
