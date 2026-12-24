//! The batch upload path against a mock runtime.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use desktop_core::audio::FRAME_SAMPLES;
use desktop_core::audio::encode::Encoder;
use desktop_core::spool::{PieceState, SessionDir, Spool};
use desktop_core::upload::{self, UploadEvent, UploadOptions};
use tokio::sync::{Notify, mpsc};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const DEVICE_TOKEN: &str = "ozd_THISISAVERYOBVIOUSFAKEDEVICETOKEN";

fn spool(name: &str) -> Spool {
    let dir = std::env::temp_dir().join(format!("oz-desktop-upload-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    Spool::new(dir)
}

fn piece(s: &SessionDir, stream: &str, start_ms: i64, frames: usize) {
    let mut enc = Encoder::new().unwrap();
    let samples: Vec<f32> = (0..frames * FRAME_SAMPLES)
        .map(|i| (i as f32 * 0.05).sin() * 0.2)
        .collect();
    let mut w = s.open_piece(stream, start_ms, enc.pre_skip()).unwrap();
    let mut packets = Vec::new();
    enc.push(&samples, |p| packets.push(p)).unwrap();
    for p in packets {
        w.write(p).unwrap();
    }
    w.finish(PieceState::Pending).unwrap().unwrap();
}

/// The `meta` part of a multipart body.
fn meta_of(req: &Request) -> serde_json::Value {
    let body = String::from_utf8_lossy(&req.body);
    let start = body.find("{\"content_sha256\"").expect("meta part");
    let end = start + body[start..].find("\r\n--").expect("end of meta part");
    serde_json::from_str(&body[start..end]).unwrap()
}

fn opts() -> UploadOptions {
    UploadOptions {
        retry_min: Duration::from_millis(20),
        retry_max: Duration::from_millis(80),
        rejected_wait: Duration::from_secs(3600),
        idle: Duration::from_millis(50),
        ..UploadOptions::default()
    }
}

fn client(server: &MockServer) -> upload::Target {
    upload::Target {
        http: desktop_core::http::client(),
        base_url: server.uri(),
        token: DEVICE_TOKEN.into(),
    }
}

async fn next(rx: &mut mpsc::UnboundedReceiver<UploadEvent>) -> UploadEvent {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("an event in time")
        .expect("uploader running")
}

#[tokio::test]
async fn uploads_the_queue_oldest_first_with_capture_fields() {
    let runtime = MockServer::start().await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    Mock::given(method("POST"))
        .and(path("/v1/audio"))
        .and(header(
            "authorization",
            format!("Bearer {DEVICE_TOKEN}").as_str(),
        ))
        .respond_with(move |req: &Request| {
            let meta = meta_of(req);
            log.lock().unwrap().push(meta.clone());
            ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "chunk_id": format!("chunk-{}", meta["content_sha256"].as_str().unwrap()),
                "duplicate": false,
            }))
        })
        .mount(&runtime)
        .await;

    let spool = spool("order");
    // 2026-12-08T12:15:00.000Z
    let s = spool
        .create_session("s1", 1_796_732_100_000, Some("America/Sao_Paulo".into()))
        .unwrap();
    piece(&s, "system", 60_000, 50);
    piece(&s, "mic", 0, 50);
    piece(&s, "mic", 60_000, 25);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(upload::run(
        spool.clone(),
        client(&runtime),
        Arc::new(Notify::new()),
        tx,
        opts(),
    ));
    for _ in 0..3 {
        assert!(matches!(
            next(&mut rx).await,
            UploadEvent::Uploaded {
                duplicate: false,
                ..
            }
        ));
    }
    task.abort();

    let seen = seen.lock().unwrap();
    let starts: Vec<(&str, &str)> = seen
        .iter()
        .map(|m| {
            (
                m["stream"].as_str().unwrap(),
                m["capture_start"]["at"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        starts,
        [
            ("mic", "2026-12-08T12:15:00.000Z"),
            ("mic", "2026-12-08T12:16:00.000Z"),
            ("system", "2026-12-08T12:16:00.000Z"),
        ]
    );
    assert_eq!(seen[0]["capture_start"]["kind"], "instant");
    assert_eq!(seen[0]["capture_start"]["time_zone"], "America/Sao_Paulo");
    assert_eq!(seen[0]["duration_ms"], 1000);
    assert_eq!(seen[1]["duration_ms"], 500);
    assert_eq!(seen[0]["clock_synced"], true);
    assert_eq!(seen[0]["device_ref"], "s1/mic/0");
    assert_eq!(seen[2]["session"]["id"], "s1");
    assert_eq!(seen[2]["session"]["started_at"], "2026-12-08T12:15:00.000Z");

    assert!(spool.queue().unwrap().is_empty());
    let accepted = spool.pieces_in(PieceState::Accepted).unwrap();
    assert_eq!(accepted.len(), 3);
    assert!(accepted.iter().all(|p| {
        p.meta
            .chunk_id
            .as_deref()
            .is_some_and(|c| c.starts_with("chunk-"))
    }));
    // Kept for the retention window.
    assert!(accepted.iter().all(|p| p.audio_path().exists()));
}

#[tokio::test]
async fn retries_while_offline_and_wakes_for_new_pieces() {
    let runtime = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let n = calls.clone();
    Mock::given(method("POST"))
        .and(path("/v1/audio"))
        .respond_with(move |_: &Request| {
            // Down for the first two tries.
            if n.fetch_add(1, Ordering::SeqCst) < 2 {
                return ResponseTemplate::new(503);
            }
            ResponseTemplate::new(201)
                .set_body_json(serde_json::json!({"chunk_id": "c", "duplicate": false}))
        })
        .mount(&runtime)
        .await;

    let spool = spool("offline");
    let s = spool.create_session("s1", 0, None).unwrap();
    piece(&s, "mic", 0, 10);
    let wake = Arc::new(Notify::new());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(upload::run(
        spool.clone(),
        client(&runtime),
        wake.clone(),
        tx,
        UploadOptions {
            idle: Duration::from_secs(3600),
            ..opts()
        },
    ));
    assert!(matches!(next(&mut rx).await, UploadEvent::Offline(_)));
    assert!(matches!(next(&mut rx).await, UploadEvent::Offline(_)));
    assert!(matches!(next(&mut rx).await, UploadEvent::Uploaded { .. }));
    // Idle now; a new piece and a wake send it at once.
    piece(&s, "mic", 200, 10);
    wake.notify_one();
    assert!(matches!(next(&mut rx).await, UploadEvent::Uploaded { .. }));
    task.abort();
    assert!(spool.queue().unwrap().is_empty());
}

#[tokio::test]
async fn unauthorized_stops_and_keeps_the_queue() {
    let runtime = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/audio"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "code": "unauthorized", "status": 401, "title": "Unauthorized",
        })))
        .expect(1)
        .mount(&runtime)
        .await;
    let spool = spool("unauthorized");
    let s = spool.create_session("s1", 0, None).unwrap();
    piece(&s, "mic", 0, 10);
    piece(&s, "system", 0, 10);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let end = upload::run(
        spool.clone(),
        client(&runtime),
        Arc::new(Notify::new()),
        tx,
        opts(),
    )
    .await;
    assert_eq!(end, UploadEvent::Unauthorized);
    assert_eq!(next(&mut rx).await, UploadEvent::Unauthorized);
    assert_eq!(spool.queue().unwrap().len(), 2);
}

#[tokio::test]
async fn a_refused_piece_stays_and_does_not_block_the_rest() {
    let runtime = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/audio"))
        .respond_with(|req: &Request| {
            if meta_of(req)["stream"] == "mic" {
                return ResponseTemplate::new(400).set_body_json(serde_json::json!({
                    "code": "invalid_audio", "status": 400, "title": "Bad audio",
                }));
            }
            ResponseTemplate::new(201)
                .set_body_json(serde_json::json!({"chunk_id": "c", "duplicate": true}))
        })
        .mount(&runtime)
        .await;
    let spool = spool("refused");
    let s = spool.create_session("s1", 0, None).unwrap();
    piece(&s, "mic", 0, 10);
    piece(&s, "system", 100, 10);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(upload::run(
        spool.clone(),
        client(&runtime),
        Arc::new(Notify::new()),
        tx,
        opts(),
    ));
    assert!(matches!(next(&mut rx).await, UploadEvent::Rejected { key, .. } if key == "s1/mic/0"));
    assert!(matches!(
        next(&mut rx).await,
        UploadEvent::Uploaded {
            duplicate: true,
            ..
        }
    ));
    task.abort();
    let queue = spool.queue().unwrap();
    assert_eq!(queue.len(), 1);
    assert!(queue[0].audio_path().exists());
}

#[tokio::test]
async fn a_runtime_without_sessions_gets_chunks_without_one() {
    let runtime = MockServer::start().await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    Mock::given(method("POST"))
        .and(path("/v1/audio"))
        .respond_with(move |req: &Request| {
            let meta = meta_of(req);
            log.lock().unwrap().push(meta.get("session").is_some());
            if meta.get("session").is_some() {
                // What a runtime before sdk-effect 1.1 says about an unknown field.
                return ResponseTemplate::new(400).set_body_json(serde_json::json!({
                    "code": "invalid_request", "status": 400, "title": "Bad request",
                    "detail": "meta: unexpected property \"session\"",
                }));
            }
            ResponseTemplate::new(201)
                .set_body_json(serde_json::json!({"chunk_id": "c", "duplicate": false}))
        })
        .mount(&runtime)
        .await;
    let spool = spool("no-sessions");
    let s = spool.create_session("s1", 0, None).unwrap();
    piece(&s, "mic", 0, 10);
    piece(&s, "mic", 200, 10);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(upload::run(
        spool.clone(),
        client(&runtime),
        Arc::new(Notify::new()),
        tx,
        opts(),
    ));
    assert!(matches!(next(&mut rx).await, UploadEvent::Uploaded { .. }));
    assert!(matches!(next(&mut rx).await, UploadEvent::Uploaded { .. }));
    task.abort();
    // One refusal, then it stops sending the field.
    assert_eq!(*seen.lock().unwrap(), [true, false, false]);
}
