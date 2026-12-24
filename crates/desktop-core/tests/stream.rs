//! The stream socket against a scripted `/v1/audio/stream` server.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use desktop_core::capture::synthetic::Tone;
use desktop_core::capture::{Source, StreamKind};
use desktop_core::recorder::{Options, Recorder, Tap};
use desktop_core::spool::{EndReason, Piece, PieceState, Spool};
use desktop_core::stream::{StreamConfig, StreamEvent, Streamer};
use desktop_core::time::parse_rfc3339;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

const DEVICE_TOKEN: &str = "ozd_THISISAVERYOBVIOUSFAKEDEVICETOKEN";

/// What one connection does.
#[derive(Clone, Copy, Debug)]
enum Script {
    /// Acks each second of audio, sends a draft with it, and closes on `end`.
    Normal,
    /// Like Normal, but after `acks` acks it stores one more second without
    /// acking it, then drops the connection.
    DropAfter { acks: usize },
    /// Refuses the upgrade with this status.
    Refuse(u16),
}

#[derive(Default)]
struct State {
    /// Epoch ms of the end of the stored audio.
    stored_through: Option<i64>,
    /// Session-relative values the tests check, per connection.
    starts: Vec<String>,
    auth: Vec<String>,
}

fn page_len(buf: &[u8]) -> Option<usize> {
    if buf.len() < 27 {
        return None;
    }
    assert_eq!(&buf[..4], b"OggS", "frames carry whole Ogg pages");
    let n = buf[26] as usize;
    if buf.len() < 27 + n {
        return None;
    }
    let body: usize = buf[27..27 + n].iter().map(|b| *b as usize).sum();
    let len = 27 + n + body;
    (buf.len() >= len).then_some(len)
}

async fn serve(scripts: Vec<Script>, state: Arc<Mutex<State>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        for script in scripts {
            let (tcp, _) = listener.accept().await.unwrap();
            let st = state.clone();
            let refuse = match script {
                Script::Refuse(code) => Some(code),
                _ => None,
            };
            let auth = Arc::new(Mutex::new(String::new()));
            let seen = auth.clone();
            let callback =
                move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
                    *seen.lock().unwrap() = req
                        .headers()
                        .get("authorization")
                        .map(|v| v.to_str().unwrap().to_owned())
                        .unwrap_or_default();
                    assert_eq!(req.uri().path(), "/v1/audio/stream");
                    if let Some(code) = refuse {
                        let mut e = ErrorResponse::new(Some("refused".into()));
                        *e.status_mut() = code.try_into().unwrap();
                        return Err(e);
                    }
                    Ok(resp)
                };
            let Ok(ws) = tokio_tungstenite::accept_hdr_async(tcp, callback).await else {
                continue;
            };
            st.lock().unwrap().auth.push(auth.lock().unwrap().clone());
            run_connection(ws, script, st).await;
        }
    });
    base
}

async fn run_connection(
    ws: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    script: Script,
    state: Arc<Mutex<State>>,
) {
    let (mut tx, mut rx) = ws.split();
    let Some(Ok(Message::Text(first))) = rx.next().await else {
        return;
    };
    let start: serde_json::Value = serde_json::from_str(first.as_str()).unwrap();
    assert_eq!(start["type"], "start");
    assert_eq!(start["stream"], "mic");
    assert_eq!(start["clock_synced"], true);
    assert!(start["session"]["id"].is_string());
    let at = start["capture_start"]["at"].as_str().unwrap().to_owned();
    let capture_start = parse_rfc3339(&at).unwrap();
    state.lock().unwrap().starts.push(at);
    let stored = state.lock().unwrap().stored_through;
    let ready = serde_json::json!({
        "type": "ready", "stream_session_id": "test", "max_segment_ms": 30000,
        "stored_through": stored.map(desktop_core::time::rfc3339), "drafts": true,
    });
    tx.send(Message::text(ready.to_string())).await.unwrap();

    let mut buf = Vec::new();
    let mut pre_skip = 0i64;
    let mut pages = 0;
    let mut received_ms = 0i64;
    let mut acked_ms = 0i64;
    let mut acks = 0usize;
    while let Some(Ok(msg)) = rx.next().await {
        match msg {
            Message::Binary(b) => {
                buf.extend_from_slice(&b);
                while let Some(len) = page_len(&buf) {
                    let page: Vec<u8> = buf.drain(..len).collect();
                    pages += 1;
                    if pages == 1 {
                        let n = page[26] as usize;
                        let body = &page[27 + n..];
                        assert_eq!(&body[..8], b"OpusHead");
                        pre_skip = i64::from(u16::from_le_bytes([body[10], body[11]]));
                        continue;
                    }
                    let granule = i64::from_le_bytes(page[6..14].try_into().unwrap());
                    if granule > 0 {
                        received_ms = (granule - pre_skip) / 48;
                    }
                }
                if received_ms - acked_ms >= 1000 {
                    if let Script::DropAfter { acks: n } = script
                        && acks == n
                    {
                        // Stored, but the ack never leaves: the socket dies first.
                        state.lock().unwrap().stored_through = Some(capture_start + received_ms);
                        return;
                    }
                    state.lock().unwrap().stored_through = Some(capture_start + received_ms);
                    let ack = serde_json::json!({"type": "ack", "chunk_id": format!("c{acks}"), "start_ms": acked_ms, "end_ms": received_ms});
                    let draft = serde_json::json!({"type": "draft", "text": format!("heard {acked_ms}"), "start_ms": acked_ms, "end_ms": received_ms, "is_final": true});
                    tx.send(Message::text(ack.to_string())).await.unwrap();
                    tx.send(Message::text(draft.to_string())).await.unwrap();
                    acked_ms = received_ms;
                    acks += 1;
                }
            }
            Message::Text(t) => {
                let m: serde_json::Value = serde_json::from_str(t.as_str()).unwrap();
                match m["type"].as_str().unwrap() {
                    "ping" => tx.send(Message::text(r#"{"type":"pong"}"#)).await.unwrap(),
                    "end" => {
                        if received_ms > acked_ms {
                            state.lock().unwrap().stored_through =
                                Some(capture_start + received_ms);
                            let ack = serde_json::json!({"type": "ack", "chunk_id": "last", "start_ms": acked_ms, "end_ms": received_ms});
                            tx.send(Message::text(ack.to_string())).await.unwrap();
                        }
                        tx.send(Message::text(r#"{"type":"closed"}"#))
                            .await
                            .unwrap();
                        let _ = tx.close().await;
                        return;
                    }
                    other => panic!("unexpected {other}"),
                }
            }
            _ => {}
        }
    }
}

fn spool(name: &str) -> Spool {
    let dir = std::env::temp_dir().join(format!("oz-desktop-stream-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    Spool::new(dir)
}

struct Run {
    pieces: Vec<Piece>,
    events: Vec<StreamEvent>,
}

/// Records the mic for `secs` of tone at 4x speed with a socket to `base`.
async fn record(spool: &Spool, base: &str, secs: u64) -> Run {
    let _ = env_logger::builder().is_test(true).try_init();
    let (tap_tx, tap_rx) = mpsc::unbounded_channel();
    let live = Arc::new(AtomicBool::new(false));
    let opts = Options {
        piece_ms: 2_000,
        taps: vec![(
            StreamKind::Mic,
            Tap {
                tx: tap_tx,
                live: live.clone(),
            },
        )],
        ..Options::default()
    };
    let sources: Vec<(StreamKind, Box<dyn Source>)> = vec![(
        StreamKind::Mic,
        Box::new(Tone {
            speed: 4.0,
            ..Tone::new(300.0, 48_000)
        }),
    )];
    let sp = spool.clone();
    let rec = tokio::task::spawn_blocking(move || Recorder::start(&sp, sources, opts).unwrap())
        .await
        .unwrap();
    let mut cfg = StreamConfig::new(base, DEVICE_TOKEN, StreamKind::Mic, rec.session().clone());
    cfg.retry_min = Duration::from_millis(50);
    cfg.hold_for = Duration::from_secs(30);
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let streamer = Streamer::new(
        cfg,
        spool.clone(),
        tap_rx,
        live,
        rec.cutter(StreamKind::Mic).unwrap(),
        Arc::new(Notify::new()),
        ev_tx,
    );
    let task = tokio::spawn(streamer.run());
    tokio::time::sleep(Duration::from_secs(secs)).await;
    let meta = tokio::task::spawn_blocking(move || rec.stop(EndReason::Stopped).unwrap())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), task)
        .await
        .unwrap()
        .unwrap();
    let mut events = Vec::new();
    while let Ok(e) = ev_rx.try_recv() {
        events.push(e);
    }
    eprintln!("events: {events:?}");
    let mut pieces = spool.session(&meta.id).unwrap().pieces().unwrap();
    pieces.sort_by_key(|p| p.meta.start_ms);
    Run { pieces, events }
}

/// Pieces line up back to back with no overlap.
fn assert_contiguous(pieces: &[Piece]) {
    for pair in pieces.windows(2) {
        assert_eq!(
            pair[0].meta.end_ms(),
            pair[1].meta.start_ms,
            "{:?} then {:?}",
            pair[0].meta,
            pair[1].meta
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streams_and_marks_acked_audio_accepted() {
    let state = Arc::new(Mutex::new(State::default()));
    let base = serve(vec![Script::Normal], state.clone()).await;
    let spool = spool("normal");
    let run = record(&spool, &base, 3).await;

    assert!(run.events.contains(&StreamEvent::Ready {
        kind: StreamKind::Mic,
        drafts: true
    }));
    assert!(
        run.events
            .iter()
            .any(|e| matches!(e, StreamEvent::Draft(d) if d.text.starts_with("heard")))
    );
    // The first piece (before the socket was live) is batch; the rest streamed and acked.
    let pending: Vec<_> = run
        .pieces
        .iter()
        .filter(|p| p.meta.state == PieceState::Pending)
        .collect();
    assert!(pending.len() <= 1, "{pending:?}");
    assert!(
        run.pieces
            .iter()
            .all(|p| p.meta.state != PieceState::Streaming)
    );
    let accepted = run
        .pieces
        .iter()
        .filter(|p| p.meta.state == PieceState::Accepted)
        .count();
    assert!(accepted >= 3, "{accepted}");
    assert_contiguous(&run.pieces);
    assert_eq!(
        state.lock().unwrap().auth,
        [format!("Bearer {DEVICE_TOKEN}")]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_socket_backfills_only_what_was_not_stored() {
    let state = Arc::new(Mutex::new(State::default()));
    let base = serve(
        vec![Script::DropAfter { acks: 2 }, Script::Normal],
        state.clone(),
    )
    .await;
    let spool = spool("drop");
    let run = record(&spool, &base, 5).await;

    assert!(
        run.events
            .iter()
            .any(|e| matches!(e, StreamEvent::Disconnected { .. }))
    );
    let st = state.lock().unwrap();
    assert_eq!(st.starts.len(), 2, "reconnected once");
    let session_start = run.pieces[0].session.started_at_ms;
    let second_socket = parse_rfc3339(&st.starts[1]).unwrap() - session_start;
    drop(st);

    assert!(
        run.pieces
            .iter()
            .all(|p| p.meta.state != PieceState::Streaming)
    );
    assert_contiguous(&run.pieces);
    // What the first socket stored, acked or not, is accepted; the backfill
    // is only the span between that and the second socket.
    let backfill: Vec<&Piece> = run
        .pieces
        .iter()
        .filter(|p| {
            p.meta.state == PieceState::Pending && p.meta.start_ms > run.pieces[0].meta.start_ms
        })
        .collect();
    assert!(!backfill.is_empty());
    for p in &backfill {
        assert!(
            p.meta.end_ms() <= second_socket,
            "{:?} after {second_socket}",
            p.meta
        );
    }
    // The stored-but-unacked second is not in the backfill.
    let first_pending = backfill[0].meta.start_ms;
    let accepted_before: i64 = run
        .pieces
        .iter()
        .filter(|p| p.meta.state == PieceState::Accepted && p.meta.end_ms() <= first_pending)
        .map(|p| p.meta.duration_ms)
        .sum();
    assert!(accepted_before >= 3_000, "{accepted_before}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_stream_endpoint_falls_back_to_batch() {
    let state = Arc::new(Mutex::new(State::default()));
    let base = serve(vec![Script::Refuse(404)], state).await;
    let spool = spool("fallback");
    let run = record(&spool, &base, 2).await;
    assert!(
        run.events
            .iter()
            .any(|e| matches!(e, StreamEvent::Batch { .. }))
    );
    assert!(!run.pieces.is_empty());
    assert!(
        run.pieces
            .iter()
            .all(|p| p.meta.state == PieceState::Pending)
    );
    assert_contiguous(&run.pieces);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unauthorized_upgrade_is_reported() {
    let state = Arc::new(Mutex::new(State::default()));
    let base = serve(vec![Script::Refuse(401)], state).await;
    let spool = spool("unauthorized");
    let run = record(&spool, &base, 1).await;
    assert!(run.events.contains(&StreamEvent::Unauthorized));
    assert!(
        run.pieces
            .iter()
            .all(|p| p.meta.state == PieceState::Pending)
    );
}
