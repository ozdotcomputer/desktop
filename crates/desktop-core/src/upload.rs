//! The batch path: pending pieces go to `POST /v1/audio`, oldest first, from
//! the on-disk queue in the spool.
//!
//! The request is built here rather than with `oz-sdk`'s `upload_audio`,
//! because its meta has no `session` yet. `session` (sdk-effect 1.1) puts a
//! chunk in the same recording session as the streamed audio. A runtime
//! from before 1.1 refuses the unknown field; the uploader then sends
//! without it. Move back to `oz-sdk` once sdk-rust has the field.
//!
//! The queue is the spool's files, so it survives restarts and offline days.
//! A piece is marked accepted only after the runtime acks it, and its audio
//! is removed 48 hours later. A piece the runtime never accepted stays.
//!
//! Retries are safe: the runtime dedupes `/v1/audio` on the chunk's content
//! hash (`content_sha256`), and a pending piece's bytes
//! never change, so a repeat comes back `duplicate: true`. The wire has no
//! separate `Idempotency-Key` header today; the content hash is that key.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use oz_sdk::{AudioMeta, AudioUploaded, CaptureStart};
use reqwest::multipart::{Form, Part};
use serde::Serialize;
use sha2::{Digest, Sha256};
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

/// The paired runtime the queue goes to.
#[derive(Clone)]
pub struct Target {
    pub http: reqwest::Client,
    pub base_url: String,
    pub token: String,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("base_url", &self.base_url)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// The recording session a chunk belongs to (sdk-effect 1.1 `AudioSession`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AudioSession {
    pub id: String,
    /// RFC 3339.
    pub started_at: String,
}

/// `/v1/audio` meta with the 1.1 `session` field.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChunkMeta {
    #[serde(flatten)]
    pub audio: AudioMeta,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<AudioSession>,
}

/// Why a post failed.
#[derive(Debug)]
pub struct PostError {
    /// The HTTP status, or `None` when no answer came.
    pub status: Option<u16>,
    pub message: String,
}

/// Sends one chunk to `POST /v1/audio`. Fills `content_sha256`.
pub async fn post_chunk(
    target: &Target,
    audio: Vec<u8>,
    mut meta: ChunkMeta,
) -> Result<AudioUploaded, PostError> {
    let transport = |e: reqwest::Error| PostError {
        status: None,
        message: e.without_url().to_string(),
    };
    meta.audio.content_sha256 = Sha256::digest(&audio)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let meta_json = serde_json::to_vec(&meta).map_err(|e| PostError {
        status: None,
        message: e.to_string(),
    })?;
    let form = Form::new()
        .part(
            "audio",
            Part::bytes(audio)
                .file_name("audio.opus")
                .mime_str("audio/opus")
                .map_err(transport)?,
        )
        // application/json makes the runtime read meta as a field, not a file.
        .part(
            "meta",
            Part::bytes(meta_json)
                .mime_str("application/json")
                .map_err(transport)?,
        );
    let res = target
        .http
        .post(format!(
            "{}/v1/audio",
            target.base_url.trim_end_matches('/')
        ))
        .bearer_auth(&target.token)
        .header(
            reqwest::header::ACCEPT,
            "application/json, application/problem+json",
        )
        .multipart(form)
        .send()
        .await
        .map_err(transport)?;
    let status = res.status();
    let body = res.bytes().await.map_err(transport)?;
    if !status.is_success() {
        let detail = String::from_utf8_lossy(&body[..body.len().min(500)]).into_owned();
        return Err(PostError {
            status: Some(status.as_u16()),
            message: format!("POST /v1/audio: HTTP {}: {detail}", status.as_u16()),
        });
    }
    let ack: AudioUploaded = serde_json::from_slice(&body).map_err(|e| PostError {
        status: Some(status.as_u16()),
        message: format!("POST /v1/audio: bad ack: {e}"),
    })?;
    if ack.chunk_id.is_empty() {
        return Err(PostError {
            status: Some(status.as_u16()),
            message: "POST /v1/audio: ack has no chunk_id".into(),
        });
    }
    Ok(ack)
}

/// The `meta` part for a piece, with its session.
pub fn chunk_meta_for(piece: &Piece) -> ChunkMeta {
    ChunkMeta {
        audio: meta_for(piece),
        session: Some(AudioSession {
            id: piece.session.id.clone(),
            started_at: piece.session.started_at.clone(),
        }),
    }
}

/// The `meta` fields `oz-sdk` knows, for a piece.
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

/// Whether the runtime takes `session` on `/v1/audio`; learned per run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sessions {
    Send,
    Refused,
}

async fn send_one(
    target: &Target,
    piece: &mut Piece,
    events: &mpsc::UnboundedSender<UploadEvent>,
    sessions: &mut Sessions,
) -> Sent {
    let audio = {
        let p = piece.clone();
        match tokio::task::spawn_blocking(move || p.read_audio()).await {
            Ok(Ok(a)) => a,
            Ok(Err(e)) => return Sent::Retry(format!("could not read {}: {e}", piece.key())),
            Err(e) => return Sent::Retry(e.to_string()),
        }
    };
    let mut meta = chunk_meta_for(piece);
    if *sessions == Sessions::Refused {
        meta.session = None;
    }
    let mut result = post_chunk(target, audio.clone(), meta.clone()).await;
    if let Err(e) = &result
        && e.status == Some(400)
        && meta.session.is_some()
        && e.message.contains("session")
    {
        // A runtime from before sdk-effect 1.1: send what it knows.
        log::info!("the runtime does not take a session on /v1/audio; sending without");
        *sessions = Sessions::Refused;
        meta.session = None;
        result = post_chunk(target, audio, meta).await;
    }
    match result {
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
        Err(e) => match e.status {
            Some(401) => Sent::Stop(UploadEvent::Unauthorized),
            Some(426) => Sent::Stop(UploadEvent::UpgradeRequired),
            Some(408 | 429) | None => Sent::Retry(e.message),
            Some(s) if s >= 500 => Sent::Retry(e.message),
            Some(_) => Sent::Rejected(e.message),
        },
    }
}

/// Uploads the queue until 401 or 426 stops it. `wake` is notified when a
/// piece joins the queue. Runs on tokio.
pub async fn run(
    spool: Spool,
    target: Target,
    wake: Arc<Notify>,
    events: mpsc::UnboundedSender<UploadEvent>,
    opts: UploadOptions,
) -> UploadEvent {
    let mut backoff = opts.retry_min;
    let mut refused: HashMap<String, Instant> = HashMap::new();
    let mut sessions = Sessions::Send;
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
            match send_one(&target, &mut piece, &events, &mut sessions).await {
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
