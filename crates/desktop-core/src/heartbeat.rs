//! `PUT /v1/device/heartbeat` through `oz-sdk`.

use std::time::Duration;

use oz_sdk::{Client, Heartbeat, HeartbeatAccepted};

/// Time between heartbeats. `GET /v1/device/config` has no heartbeat cadence
/// field yet, so this is the Edge Device's default (five minutes). Use the
/// config's value once the wire carries one.
pub const INTERVAL: Duration = Duration::from_secs(300);

/// Wait before the next try after a failed heartbeat.
pub const RETRY: Duration = Duration::from_secs(30);

/// What one heartbeat found.
#[derive(Debug)]
pub enum Beat {
    /// The runtime saw this device.
    Ok(HeartbeatAccepted),
    /// 401: the token no longer works. The device was removed (or re-paired
    /// elsewhere). Clear the token and sign in again.
    Removed,
    /// 426: this app is too old for the runtime.
    UpgradeRequired,
    /// No answer, or an error that a later try may fix.
    Offline(String),
}

/// Sends one heartbeat. It carries no fields: recording, capture and disk
/// state arrive with capture in a later version.
pub async fn beat(client: &Client) -> Beat {
    match client.send_heartbeat(&Heartbeat::default()).await {
        Ok(accepted) => Beat::Ok(accepted),
        Err(e) => match e.api() {
            Some(api) if api.status == 401 => Beat::Removed,
            Some(api) if api.is_upgrade_required() => Beat::UpgradeRequired,
            _ => Beat::Offline(e.to_string()),
        },
    }
}

impl Beat {
    /// How long to wait before the next heartbeat, or `None` to stop.
    pub fn next_in(&self) -> Option<Duration> {
        match self {
            Beat::Ok(_) => Some(INTERVAL),
            Beat::Offline(_) => Some(RETRY),
            Beat::Removed | Beat::UpgradeRequired => None,
        }
    }
}
