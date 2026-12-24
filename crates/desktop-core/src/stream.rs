//! The stream path: one WebSocket to `/v1/audio/stream` per stream, carrying
//! the same Ogg Opus the recorder writes to disk.
//!
//! The wire is internal to the runtime contract until sdk-effect 1.1; this
//! client moves to sdk-rust then. Protocol: `docs/realtime-transcription.md`
//! and `packages/api-contract/src/device-stream-group.ts` in the Oz monorepo.
//!
//! How audio is kept safe:
//!
//! - A socket starts on a piece edge. While it is live, new pieces are
//!   marked `Streaming` on disk and wait for the runtime's acks; acked pieces
//!   become `Accepted`.
//! - When the socket drops, pieces past the last ack are held. The next
//!   socket's `ready` says how far the runtime stored (`stored_through`);
//!   audio before that is accepted, the rest goes to `POST /v1/audio`. So
//!   each span is stored once, by one path. If no socket comes back within
//!   [`StreamConfig::hold_for`], the held audio goes to `/v1/audio` anyway.
//! - If the stream cannot be used (no such endpoint, a refused stream), the
//!   rest of the session is batch only.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{self, Message};

use crate::audio::FRAME_MS;
use crate::audio::ogg::{self, OggOpusWriter};
use crate::capture::StreamKind;
use crate::recorder::{Cutter, Recorder, Tap, TapEvent};
use crate::spool::{PieceState, SessionMeta, Spool};
use crate::time::{parse_rfc3339, rfc3339, unix_ms};

/// One stream socket's settings.
#[derive(Debug, Clone)]
pub struct StreamConfig {
    /// The paired runtime's device URL.
    pub base_url: String,
    pub token: String,
    pub kind: StreamKind,
    pub session: SessionMeta,
    pub retry_min: Duration,
    pub retry_max: Duration,
    /// The contract asks for a frame at least every 30 s.
    pub ping_every: Duration,
    /// No frame from the runtime for this long: the socket is dead.
    pub idle_timeout: Duration,
    /// On stop, how long to wait for the last acks and `closed`.
    pub end_wait: Duration,
    /// How long unacked audio waits for a new socket before it is uploaded.
    pub hold_for: Duration,
}

impl StreamConfig {
    pub fn new(
        base_url: &str,
        token: &str,
        kind: StreamKind,
        session: SessionMeta,
    ) -> StreamConfig {
        StreamConfig {
            base_url: base_url.to_owned(),
            token: token.to_owned(),
            kind,
            session,
            retry_min: Duration::from_secs(1),
            retry_max: Duration::from_secs(60),
            ping_every: Duration::from_secs(20),
            idle_timeout: Duration::from_secs(60),
            end_wait: Duration::from_secs(15),
            hold_for: Duration::from_secs(30),
        }
    }
}

/// The socket ends of each stream's tap, until the recorder has started.
pub struct TapEnds(
    Vec<(
        StreamKind,
        mpsc::UnboundedReceiver<TapEvent>,
        Arc<AtomicBool>,
    )>,
);

/// Taps to put in `recorder::Options::taps`, and their ends for [`TapEnds::spawn`].
pub fn taps(kinds: &[StreamKind]) -> (Vec<(StreamKind, Tap)>, TapEnds) {
    let mut taps = Vec::new();
    let mut ends = Vec::new();
    for &kind in kinds {
        let (tx, rx) = mpsc::unbounded_channel();
        let live = Arc::new(AtomicBool::new(false));
        taps.push((
            kind,
            Tap {
                tx,
                live: live.clone(),
            },
        ));
        ends.push((kind, rx, live));
    }
    (taps, TapEnds(ends))
}

impl TapEnds {
    /// Starts one socket per stream of `rec` on `rt`. Each task ends after
    /// the recording stops and its audio is settled.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        self,
        rt: &tokio::runtime::Handle,
        rec: &Recorder,
        base_url: &str,
        token: &str,
        spool: &Spool,
        wake: &Arc<Notify>,
        events: &mpsc::UnboundedSender<StreamEvent>,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        self.0
            .into_iter()
            .filter_map(|(kind, rx, live)| {
                let cutter = rec.cutter(kind)?;
                let cfg = StreamConfig::new(base_url, token, kind, rec.session().clone());
                let s = Streamer::new(
                    cfg,
                    spool.clone(),
                    rx,
                    live,
                    cutter,
                    wake.clone(),
                    events.clone(),
                );
                Some(rt.spawn(s.run()))
            })
            .collect()
    }
}

/// A draft line, display only, in ms from the session start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftLine {
    pub kind: StreamKind,
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub is_final: bool,
}

/// What a socket tells the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    Ready {
        kind: StreamKind,
        drafts: bool,
    },
    Draft(DraftLine),
    DraftsUnavailable {
        kind: StreamKind,
        reason: String,
    },
    /// The runtime stored audio up to here, in ms from the session start.
    Stored {
        kind: StreamKind,
        through_ms: i64,
    },
    Disconnected {
        kind: StreamKind,
        reason: String,
    },
    /// The stream cannot be used; the rest of this session is batch only.
    Batch {
        kind: StreamKind,
        reason: String,
    },
    /// The upgrade answered 401.
    Unauthorized,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ServerMsg {
    Ready {
        #[serde(default)]
        stored_through: Option<String>,
        #[serde(default)]
        drafts: bool,
    },
    Ack {
        start_ms: i64,
        end_ms: i64,
    },
    Ping,
    Pong,
    Closed,
    Error {
        code: String,
        detail: String,
    },
    Draft {
        text: String,
        start_ms: i64,
        end_ms: i64,
        is_final: bool,
    },
    DraftsUnavailable {
        reason: String,
    },
}

/// Errors after which the stream is not tried again this session: the
/// runtime refuses what this client sends.
const FATAL_CODES: [&str; 5] = [
    "expected_start",
    "invalid_audio",
    "segment_too_large",
    "frame_too_large",
    "invalid_start",
];

enum Connected {
    Socket(
        Box<
            tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
        >,
    ),
    Retry(String),
    Unavailable(String),
    Unauthorized,
}

/// How a socket ended.
enum Ended {
    /// Recording stopped; the runtime closed cleanly or the wait ran out.
    Done,
    /// The runtime closed after `end` for a gap in the audio; open a new one.
    Gap,
    Dropped(String),
    Fatal(String),
}

/// The `ws(s)://` URL of the stream endpoint.
pub fn stream_url(base_url: &str) -> Option<String> {
    let base = base_url.trim().trim_end_matches('/');
    let rest = base
        .strip_prefix("https://")
        .map(|r| format!("wss://{r}"))
        .or_else(|| base.strip_prefix("http://").map(|r| format!("ws://{r}")))?;
    Some(format!("{rest}/v1/audio/stream"))
}

struct Bound {
    /// Session ms of the socket's first sample.
    start_ms: i64,
    ogg: Option<OggOpusWriter<Vec<u8>>>,
    packets: i64,
}

impl Bound {
    fn next_ms(&self) -> i64 {
        self.start_ms + self.packets * FRAME_MS as i64
    }
}

/// Runs one stream's socket for one recording session, until the recorder's
/// tap closes. Never loses audio: whatever is not acked ends up queued for
/// `POST /v1/audio`. `wake` is the uploader's.
pub struct Streamer {
    cfg: StreamConfig,
    spool: Spool,
    taps: mpsc::UnboundedReceiver<TapEvent>,
    live: Arc<AtomicBool>,
    cutter: Cutter,
    wake: Arc<Notify>,
    events: mpsc::UnboundedSender<StreamEvent>,
    tap_closed: bool,
    /// A piece marked for the socket is being written.
    streamed_open: bool,
    /// Unacked audio from a dropped socket waits since then.
    held_since: Option<Instant>,
}

impl Streamer {
    pub fn new(
        cfg: StreamConfig,
        spool: Spool,
        taps: mpsc::UnboundedReceiver<TapEvent>,
        live: Arc<AtomicBool>,
        cutter: Cutter,
        wake: Arc<Notify>,
        events: mpsc::UnboundedSender<StreamEvent>,
    ) -> Streamer {
        Streamer {
            cfg,
            spool,
            taps,
            live,
            cutter,
            wake,
            events,
            tap_closed: false,
            streamed_open: false,
            held_since: None,
        }
    }

    fn emit(&self, e: StreamEvent) {
        let _ = self.events.send(e);
    }

    pub async fn run(mut self) {
        let kind = self.cfg.kind;
        let mut backoff = self.cfg.retry_min;
        loop {
            self.release_if_held_too_long();
            if self.tap_closed {
                self.settle(None, true, true);
                return;
            }
            match self.connect().await {
                Connected::Socket(ws) => {
                    backoff = self.cfg.retry_min;
                    match self.session(*ws).await {
                        Ended::Done => return,
                        Ended::Gap => {}
                        Ended::Dropped(reason) => {
                            log::info!("{} stream dropped: {reason}", kind.label());
                            self.emit(StreamEvent::Disconnected { kind, reason });
                        }
                        Ended::Fatal(reason) => return self.batch(reason).await,
                    }
                }
                Connected::Retry(reason) => {
                    log::info!(
                        "{} stream not connected, retrying in {backoff:?}: {reason}",
                        kind.label()
                    );
                    self.emit(StreamEvent::Disconnected { kind, reason });
                    self.drain_for(backoff).await;
                    backoff = (backoff * 2).min(self.cfg.retry_max);
                }
                Connected::Unavailable(reason) => return self.batch(reason).await,
                Connected::Unauthorized => {
                    self.emit(StreamEvent::Unauthorized);
                    return self
                        .batch("the runtime refused the device token".into())
                        .await;
                }
            }
        }
    }

    /// The rest of the session goes through `/v1/audio`.
    async fn batch(mut self, reason: String) {
        log::warn!(
            "{} stream unavailable, using batch upload: {reason}",
            self.cfg.kind.label()
        );
        self.live.store(false, Ordering::SeqCst);
        self.emit(StreamEvent::Batch {
            kind: self.cfg.kind,
            reason,
        });
        self.cutter.cut();
        self.wait_streamed_closed().await;
        self.settle(None, true, true);
        // New pieces are batch now; nothing more to do here.
    }

    fn release_if_held_too_long(&mut self) {
        if self
            .held_since
            .is_some_and(|t| t.elapsed() >= self.cfg.hold_for)
        {
            self.settle(None, true, true);
        }
    }

    async fn connect(&mut self) -> Connected {
        let Some(url) = stream_url(&self.cfg.base_url) else {
            return Connected::Unavailable(format!("bad runtime URL {}", self.cfg.base_url));
        };
        let mut req = match url.as_str().into_client_request() {
            Ok(r) => r,
            Err(e) => return Connected::Unavailable(e.to_string()),
        };
        let headers = req.headers_mut();
        let auth = format!("Bearer {}", self.cfg.token);
        match auth.parse() {
            Ok(v) => headers.insert(tungstenite::http::header::AUTHORIZATION, v),
            Err(_) => {
                return Connected::Unavailable("the device token is not a valid header".into());
            }
        };
        if let Ok(v) = crate::USER_AGENT.parse() {
            headers.insert(tungstenite::http::header::USER_AGENT, v);
        }
        match tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async(req),
        )
        .await
        {
            Err(_) => Connected::Retry("connect timed out".into()),
            Ok(Ok((ws, _))) => Connected::Socket(Box::new(ws)),
            Ok(Err(tungstenite::Error::Http(resp))) => {
                let status = resp.status().as_u16();
                match status {
                    401 => Connected::Unauthorized,
                    408 | 429 | 500..=599 => Connected::Retry(format!("HTTP {status}")),
                    _ => Connected::Unavailable(format!("the runtime answered HTTP {status}")),
                }
            }
            Ok(Err(e)) => Connected::Retry(e.to_string()),
        }
    }

    fn note(&mut self, ev: &TapEvent) {
        match ev {
            TapEvent::Opened { streamed: true, .. } => self.streamed_open = true,
            TapEvent::Closed { streamed: true, .. } => self.streamed_open = false,
            _ => {}
        }
    }

    /// Waits `d`, keeping up with the recorder; returns early when it stops.
    async fn drain_for(&mut self, d: Duration) {
        let until = Instant::now() + d;
        while !self.tap_closed {
            let hold_left = self
                .held_since
                .map(|t| (t + self.cfg.hold_for).saturating_duration_since(Instant::now()));
            let wake_at = hold_left.map_or(until, |h| until.min(Instant::now() + h));
            tokio::select! {
                ev = self.taps.recv() => match ev {
                    Some(ev) => self.note(&ev),
                    None => self.tap_closed = true,
                },
                _ = tokio::time::sleep_until(wake_at) => {
                    self.release_if_held_too_long();
                    if Instant::now() >= until {
                        return;
                    }
                }
            }
        }
    }

    /// Waits for the piece the socket was writing to close on disk.
    async fn wait_streamed_closed(&mut self) {
        let until = Instant::now() + Duration::from_secs(5);
        while self.streamed_open && !self.tap_closed {
            match tokio::time::timeout_at(until, self.taps.recv()).await {
                Ok(Some(ev)) => self.note(&ev),
                Ok(None) => self.tap_closed = true,
                Err(_) => {
                    log::warn!("{} piece did not close in time", self.cfg.kind.label());
                    return;
                }
            }
        }
    }

    /// Applies what the runtime stored (`stored_ms` from the session start)
    /// to this stream's streaming pieces. Pieces fully before it are
    /// accepted; with `split`, a piece across it keeps only the unstored
    /// tail. With `release`, what is left goes to the upload queue.
    fn settle(&mut self, stored_ms: Option<i64>, split: bool, release: bool) {
        if release {
            self.held_since = None;
        }
        let now = unix_ms(std::time::SystemTime::now());
        let session = match self.spool.session(&self.cfg.session.id) {
            Ok(s) => s,
            Err(e) => return log::error!("session {} not readable: {e}", self.cfg.session.id),
        };
        let mut pieces: Vec<_> = match session.pieces() {
            Ok(ps) => ps
                .into_iter()
                .filter(|p| {
                    p.meta.stream == self.cfg.kind.label() && p.meta.state == PieceState::Streaming
                })
                .collect(),
            Err(e) => return log::error!("pieces not readable: {e}"),
        };
        pieces.sort_by_key(|p| p.meta.start_ms);
        let mut released = false;
        for mut p in pieces {
            let result = (|| -> std::io::Result<()> {
                if let Some(stored) = stored_ms {
                    if p.meta.end_ms() <= stored {
                        return p.mark_accepted(None, now);
                    }
                    if split && p.meta.start_ms < stored && !p.split_stored(stored, now)? {
                        return Ok(());
                    }
                }
                if release {
                    p.set_state(PieceState::Pending)?;
                    released = true;
                }
                Ok(())
            })();
            if let Err(e) = result {
                // The piece stays Streaming; the next start queues it.
                log::error!("piece {} not settled: {e}", p.key());
            }
        }
        if released {
            self.wake.notify_one();
        }
    }

    fn start_message(&self, start_ms: i64) -> String {
        let s = &self.cfg.session;
        let capture_start = oz_sdk::CaptureStart::instant(
            rfc3339(s.started_at_ms + start_ms),
            s.time_zone.as_deref(),
        );
        serde_json::json!({
            "type": "start",
            "capture_start": capture_start,
            "clock_synced": true,
            "stream": self.cfg.kind.label(),
            "session": { "id": s.id, "started_at": s.started_at },
        })
        .to_string()
    }

    /// One live socket. Returns how it ended, with its pieces settled.
    async fn session(
        &mut self,
        ws: tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) -> Ended {
        let kind = self.cfg.kind;
        let (mut tx, mut rx) = ws.split();
        // New pieces belong to this socket from the next edge on.
        self.live.store(true, Ordering::SeqCst);
        self.cutter.cut();

        let mut bound: Option<Bound> = None;
        let mut acked_ms = 0i64;
        let mut closed = false;
        let mut gap = false;
        let mut fatal: Option<String> = None;
        let mut dropped: Option<String> = None;
        let mut ending: Option<Instant> = None;
        let mut last_rx = Instant::now();
        let mut ping =
            tokio::time::interval_at(Instant::now() + self.cfg.ping_every, self.cfg.ping_every);

        macro_rules! send {
            ($m:expr) => {
                if let Err(e) = tx.send($m).await {
                    dropped = Some(e.to_string());
                    break;
                }
            };
        }

        loop {
            let end_at = ending.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
            tokio::select! {
                ev = self.taps.recv(), if ending.is_none() => {
                    let Some(ev) = ev else {
                        // Recording stopped: send the rest and ask the runtime to store it.
                        self.tap_closed = true;
                        let Some(b) = bound.as_mut() else { break };
                        if let Some(w) = b.ogg.take()
                            && let Ok(rest) = w.finish()
                            && !rest.is_empty()
                        {
                            send!(Message::binary(rest));
                        }
                        send!(Message::text(r#"{"type":"end"}"#));
                        ending = Some(Instant::now() + self.cfg.end_wait);
                        continue;
                    };
                    self.note(&ev);
                    match ev {
                        TapEvent::Opened { start_ms, pre_skip, streamed: true } => match bound.as_mut() {
                            None => {
                                let ogg = match OggOpusWriter::new(Vec::new(), ogg::new_serial(), pre_skip) {
                                    Ok(w) => w,
                                    Err(e) => { fatal = Some(e.to_string()); break; }
                                };
                                send!(Message::text(self.start_message(start_ms)));
                                bound = Some(Bound { start_ms, ogg: Some(ogg), packets: 0 });
                            }
                            Some(b) if b.next_ms() != start_ms => {
                                // A gap (sleep, low disk): this socket's timeline ends here.
                                self.live.store(false, Ordering::SeqCst);
                                self.cutter.cut();
                                gap = true;
                                if let Some(w) = b.ogg.take()
                                    && let Ok(rest) = w.finish()
                                    && !rest.is_empty()
                                {
                                    send!(Message::binary(rest));
                                }
                                send!(Message::text(r#"{"type":"end"}"#));
                                ending = Some(Instant::now() + self.cfg.end_wait);
                            }
                            Some(_) => {}
                        },
                        TapEvent::Packet(p) => {
                            if let Some(b) = bound.as_mut()
                                && let Some(w) = b.ogg.as_mut()
                            {
                                b.packets += 1;
                                match w.write(p) {
                                    Ok(true) => {
                                        let page = std::mem::take(w.get_mut());
                                        send!(Message::binary(page));
                                    }
                                    Ok(false) => {}
                                    Err(e) => { fatal = Some(e.to_string()); break; }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                msg = rx.next() => {
                    let msg = match msg {
                        Some(Ok(m)) => m,
                        Some(Err(e)) => { dropped = Some(e.to_string()); break; }
                        None => { dropped = Some("the runtime closed the socket".into()); break; }
                    };
                    last_rx = Instant::now();
                    let text = match msg {
                        Message::Text(t) => t,
                        Message::Close(_) => { dropped = Some("the runtime closed the socket".into()); break; }
                        _ => continue,
                    };
                    let parsed: ServerMsg = match serde_json::from_str(text.as_str()) {
                        Ok(m) => m,
                        Err(e) => { log::debug!("ignoring stream message: {e}"); continue; }
                    };
                    match parsed {
                        ServerMsg::Ready { stored_through, drafts } => {
                            let stored = stored_through
                                .as_deref()
                                .and_then(parse_rfc3339)
                                .map(|at| at - self.cfg.session.started_at_ms);
                            // Audio an earlier socket left unacked: stored or uploaded, once.
                            self.settle(stored, true, true);
                            self.emit(StreamEvent::Ready { kind, drafts });
                        }
                        ServerMsg::Ack { start_ms, end_ms } => {
                            if start_ms <= acked_ms + FRAME_MS as i64 {
                                acked_ms = acked_ms.max(end_ms);
                            }
                            if let Some(b) = &bound {
                                let through = b.start_ms + acked_ms;
                                self.settle(Some(through), false, false);
                                self.emit(StreamEvent::Stored { kind, through_ms: through });
                            }
                        }
                        ServerMsg::Draft { text, start_ms, end_ms, is_final } => {
                            if let Some(b) = &bound {
                                self.emit(StreamEvent::Draft(DraftLine {
                                    kind,
                                    start_ms: b.start_ms + start_ms,
                                    end_ms: b.start_ms + end_ms,
                                    text,
                                    is_final,
                                }));
                            }
                        }
                        ServerMsg::DraftsUnavailable { reason } => {
                            self.emit(StreamEvent::DraftsUnavailable { kind, reason });
                        }
                        ServerMsg::Ping => send!(Message::text(r#"{"type":"pong"}"#)),
                        ServerMsg::Pong => {}
                        ServerMsg::Closed => { closed = true; break; }
                        ServerMsg::Error { code, detail } => {
                            log::warn!("{} stream error {code}: {detail}", kind.label());
                            if FATAL_CODES.contains(&code.as_str()) {
                                fatal = Some(format!("{code}: {detail}"));
                                break;
                            }
                            dropped = Some(format!("{code}: {detail}"));
                        }
                    }
                }
                _ = ping.tick(), if ending.is_none() => {
                    if last_rx.elapsed() >= self.cfg.idle_timeout {
                        dropped = Some("no answer from the runtime".into());
                        break;
                    }
                    send!(Message::text(r#"{"type":"ping"}"#));
                }
                _ = tokio::time::sleep_until(end_at), if ending.is_some() => {
                    dropped = Some("the runtime did not confirm the end in time".into());
                    break;
                }
            }
        }
        let _ = tx.close().await;

        // From here new pieces are batch until the next socket.
        self.live.store(false, Ordering::SeqCst);
        self.cutter.cut();
        self.wait_streamed_closed().await;
        let stored = bound.as_ref().map(|b| b.start_ms + acked_ms);
        if closed || self.tap_closed || fatal.is_some() {
            // The runtime stored all it acked; the rest is uploaded.
            self.settle(stored, true, true);
        } else {
            // Hold the rest until the next socket says what it stored.
            self.settle(stored, true, false);
            self.held_since.get_or_insert_with(Instant::now);
        }
        if let Some(reason) = fatal {
            return Ended::Fatal(reason);
        }
        if self.tap_closed {
            return Ended::Done;
        }
        if gap && closed {
            return Ended::Gap;
        }
        Ended::Dropped(dropped.unwrap_or_else(|| "the runtime closed the stream".into()))
    }
}
