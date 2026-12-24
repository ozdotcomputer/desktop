//! The batch path: pending pieces go to `POST /v1/audio` through `oz-sdk`,
//! oldest first, from the on-disk queue in the spool.
//!
//! The queue is the spool's files, so it survives restarts and offline days.
//! A piece is marked accepted only after the runtime acks it, and its audio
//! is removed 48 hours later. A piece the runtime never accepted stays.
//!
//! Retries are safe: the runtime dedupes `/v1/audio` on the chunk's content
//! hash (`content_sha256`, filled by `oz-sdk`), and a pending piece's bytes
//! never change, so a repeat comes back `duplicate: true`. The wire has no
//! separate `Idempotency-Key` header today; the content hash is that key.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use oz_sdk::{Audio, AudioMeta, CaptureStart, Client};
use tokio::sync::{Notify, mpsc};

use crate::spool::{Piece, RETENTION, Spool};
use crate::time::{rfc3339, unix_ms};

/// What the uploader tells the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadEvent {
    /// The runtime has the piece.
    Uploaded {
        key: String,
        chunk_id: String,
        duplicate: bool,
    },
    /// The runtime could not be reached, or failed; it retries.
    Offline(String),
    /// The runtime refused this piece for good. It stays on disk.
    Rejected { key: String, reason: String },
    /// 401: the device token no longer works. The uploader stopped and the
    /// queue is kept.
    Unauthorized,
    /// 426: this app is too old for the runtime. The uploader stopped.
    UpgradeRequired,
}

#[derive(Debug, Clone)]
pub struct UploadOptions {
    /// First wait after a failed try; it doubles up to `retry_max`.
    pub retry_min: Duration,
    pub retry_max: Duration,
    /// How long a refused piece waits before it is tried again.
    pub rejected_wait: Duration,
    /// Longest wait with an empty queue; pruning runs at least this often.
    pub idle: Duration,
    pub retention: Duration,
}

impl Default for UploadOptions {
    fn default() -> UploadOptions {
        UploadOptions {
            retry_min: Duration::from_secs(2),
            retry_max: Duration::from_secs(300),
            rejected_wait: Duration::from_secs(3600),
            idle: Duration::from_secs(600),
            retention: RETENTION,
        }
    }
}

/// The `meta` part for a piece.
pub fn meta_for(piece: &Piece) -> AudioMeta {
    let mut meta = AudioMeta::new(
        CaptureStart::instant(
            rfc3339(piece.capture_start_ms()),
            piece.session.time_zone.as_deref(),
        ),
        piece.meta.duration_ms,
        // Desktop clocks are kept by the OS time service.
        true,
    );
    meta.stream = Some(piece.meta.stream.clone());
    meta.device_ref = Some(piece.key());
    meta
}

/// What one try did.
enum Sent {
    Ok,
    Retry(String),
    Rejected(String),
    Stop(UploadEvent),
}

async fn send_one(
    client: &Client,
    piece: &mut Piece,
    events: &mpsc::UnboundedSender<UploadEvent>,
) -> Sent {
    let audio = {
        let p = piece.clone();
        match tokio::task::spawn_blocking(move || p.read_audio()).await {
            Ok(Ok(a)) => a,
            Ok(Err(e)) => return Sent::Retry(format!("could not read {}: {e}", piece.key())),
            Err(e) => return Sent::Retry(e.to_string()),
        }
    };
    match client
        .upload_audio(Audio::opus(audio), meta_for(piece))
        .await
    {
        Ok(ack) => {
            if let Err(e) =
                piece.mark_accepted(Some(ack.chunk_id.clone()), unix_ms(SystemTime::now()))
            {
                // Sent again later; the runtime answers duplicate.
                return Sent::Retry(format!(
                    "could not record the upload of {}: {e}",
                    piece.key()
                ));
            }
            let _ = events.send(UploadEvent::Uploaded {
                key: piece.key(),
                chunk_id: ack.chunk_id,
                duplicate: ack.duplicate,
            });
            Sent::Ok
        }
        Err(e) => match e.api() {
            Some(api) if api.status == 401 => Sent::Stop(UploadEvent::Unauthorized),
            Some(api) if api.is_upgrade_required() => Sent::Stop(UploadEvent::UpgradeRequired),
            Some(api) if api.status == 408 || api.status == 429 || api.status >= 500 => {
                Sent::Retry(e.to_string())
            }
            Some(_) => Sent::Rejected(e.to_string()),
            None => Sent::Retry(e.to_string()),
        },
    }
}

/// Uploads the queue until 401 or 426 stops it. `wake` is notified when a
/// piece joins the queue. Runs on tokio.
pub async fn run(
    spool: Spool,
    client: Client,
    wake: Arc<Notify>,
    events: mpsc::UnboundedSender<UploadEvent>,
    opts: UploadOptions,
) -> UploadEvent {
    let mut backoff = opts.retry_min;
    let mut refused: HashMap<String, Instant> = HashMap::new();
    loop {
        let s = spool.clone();
        let keep = opts.retention;
        let queue = tokio::task::spawn_blocking(move || {
            if let Err(e) = s.prune(unix_ms(SystemTime::now()), keep) {
                log::warn!("prune failed: {e}");
            }
            s.queue()
        })
        .await;
        let queue = match queue {
            Ok(Ok(q)) => q,
            Ok(Err(e)) => {
                log::warn!("upload queue not readable: {e}");
                Vec::new()
            }
            Err(e) => {
                log::warn!("upload queue not read: {e}");
                Vec::new()
            }
        };
        refused.retain(|_, until| *until > Instant::now());
        let mut sent_any = false;
        let mut failed = false;
        let queue: Vec<Piece> = queue
            .into_iter()
            .filter(|p| !refused.contains_key(&p.key()))
            .collect();
        for mut piece in queue {
            match send_one(&client, &mut piece, &events).await {
                Sent::Ok => {
                    sent_any = true;
                    backoff = opts.retry_min;
                }
                Sent::Rejected(reason) => {
                    log::warn!("runtime refused {}: {reason}", piece.key());
                    refused.insert(piece.key(), Instant::now() + opts.rejected_wait);
                    let _ = events.send(UploadEvent::Rejected {
                        key: piece.key(),
                        reason,
                    });
                }
                Sent::Retry(reason) => {
                    log::info!(
                        "upload of {} failed, retrying in {backoff:?}: {reason}",
                        piece.key()
                    );
                    let _ = events.send(UploadEvent::Offline(reason));
                    failed = true;
                    break;
                }
                Sent::Stop(event) => {
                    let _ = events.send(event.clone());
                    return event;
                }
            }
        }
        if failed {
            // A new piece is no reason to retry early: the runtime is still down.
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(opts.retry_max);
            continue;
        }
        if sent_any {
            continue;
        }
        tokio::select! {
            _ = wake.notified() => {}
            _ = tokio::time::sleep(opts.idle) => {}
        }
    }
}
