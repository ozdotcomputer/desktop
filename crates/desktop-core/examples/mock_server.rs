//! A fake gateway and runtime on one local port, for trying the app before
//! the real server routes are deployed. Sign-in is approved at once: the
//! authorize page redirects straight back to the app.
//!
//! ```sh
//! cargo run -p desktop-core --example mock_server
//! # then, in another terminal, use the printed URL as the server:
//! OZ_DESKTOP_SERVER_URL=http://127.0.0.1:<port> cargo run -p desktop
//! ```
//!
//! Set `MOCK_PAIRING=hostname_taken` or `MOCK_PAIRING=expired` to see those
//! errors, `MOCK_HEARTBEAT=removed` to answer heartbeats with 401, and
//! `MOCK_AUDIO=removed` to answer audio uploads with 401.
//!
//! `POST /v1/audio` keeps each chunk in memory and dedupes on its content
//! hash like the runtime. With `MOCK_AUDIO_DIR` set it also writes each chunk
//! there as `batch/<stream>/<capture start>.opus` with its meta beside it.
//!
//! `/v1/audio/stream` speaks the stream protocol: it stores audio at Ogg page
//! boundaries, acks every `MOCK_STREAM_ACK_MS` (default 5000) with a fake
//! draft line, answers pings, pings every 20 s, and reports `stored_through`
//! per stream on the next socket. `MOCK_STREAM=off` answers it with 404, so
//! the app falls back to batch upload. `MOCK_STREAM_DROP_AFTER_MS=<ms>` drops
//! each stream's first socket once it has that much audio, after storing the
//! last stretch without acking it, to exercise reconnect and backfill;
//! `MOCK_STREAM_DOWN_MS=<ms>` then answers upgrades with 503 for that long,
//! so the gap between sockets goes through `/v1/audio`. With
//! `MOCK_AUDIO_DIR` set each socket's bytes go to
//! `stream/<stream>/<capture start>.opus`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

#[tokio::main]
async fn main() {
    let server = MockServer::start().await;
    // One front port: stream upgrades are answered here, everything else
    // goes on to wiremock.
    let front = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", front.local_addr().unwrap());
    tokio::spawn(stream::serve(front, *server.address()));
    let pairing = std::env::var("MOCK_PAIRING").unwrap_or_default();
    let heartbeat = std::env::var("MOCK_HEARTBEAT").unwrap_or_default();

    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/oauth/authorize"),
            "token_endpoint": format!("{base}/oauth/token"),
            "registration_endpoint": format!("{base}/oauth/register"),
            "scopes_supported": ["read", "device.pair"],
            "code_challenge_methods_supported": ["S256"],
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/register"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "client_id": "mock-client",
            "token_endpoint_auth_method": "none",
        })))
        .mount(&server)
        .await;
    let issuer = base.clone();
    Mock::given(method("GET"))
        .and(path("/oauth/authorize"))
        .respond_with(move |req: &Request| {
            let q: std::collections::HashMap<String, String> =
                req.url.query_pairs().into_owned().collect();
            let mut back = url::Url::parse(&q["redirect_uri"]).expect("redirect_uri");
            back.query_pairs_mut()
                .append_pair("code", "MOCKAUTHORIZATIONCODE")
                .append_pair("state", q.get("state").map(String::as_str).unwrap_or(""))
                .append_pair("iss", &issuer);
            ResponseTemplate::new(302).insert_header("location", back.as_str())
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "MOCKGATEWAYACCESSTOKEN",
            "token_type": "Bearer",
            "expires_in": 3600,
            "scope": "device.pair",
        })))
        .mount(&server)
        .await;

    let runtime = base.clone();
    let mode = pairing.clone();
    Mock::given(method("POST"))
        .and(path("/device/pairing-codes"))
        .respond_with(move |req: &Request| {
            if mode == "hostname_taken" {
                return ResponseTemplate::new(409)
                    .set_body_json(serde_json::json!({"ok": false, "error": "hostname_taken"}));
            }
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "code": "MOCK-CODE-0000",
                "expires_at": "2099-01-01T00:00:00.000Z",
                "hostname": body["hostname"],
                "runtime_id": "mock-runtime",
                "device_base_url": runtime,
            }))
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/device-pairing/claim"))
        .respond_with(move |req: &Request| {
            if pairing == "expired" {
                return ResponseTemplate::new(404).set_body_json(
                    serde_json::json!({"ok": false, "error": "invalid_or_expired_code"}),
                );
            }
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "secret": "ozd_MOCKDEVICETOKENFORLOCALTESTSONLY",
                "runtime_id": "mock-runtime",
                "hostname": body["hostname"],
            }))
        })
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/v1/device/heartbeat"))
        .respond_with(move |_: &Request| {
            if heartbeat == "removed" {
                return ResponseTemplate::new(401).set_body_json(serde_json::json!({
                    "code": "unauthorized", "status": 401, "title": "Unauthorized",
                }));
            }
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "device_id": "mock-device-1",
                "hostname": "mock-host",
                "last_seen_at": "2099-01-01T00:00:00.000Z",
            }))
        })
        .mount(&server)
        .await;

    let audio_mode = std::env::var("MOCK_AUDIO").unwrap_or_default();
    let audio_dir = std::env::var_os("MOCK_AUDIO_DIR").map(std::path::PathBuf::from);
    let chunks: Arc<Mutex<HashMap<String, String>>> = Arc::default();
    Mock::given(method("POST"))
        .and(path("/v1/audio"))
        .respond_with(move |req: &Request| {
            if audio_mode == "removed" {
                return problem(401, "unauthorized", "Unauthorized");
            }
            let Some((audio, meta)) = audio_parts(req) else {
                return problem(400, "invalid_request", "Expected audio and meta parts");
            };
            let sha: String = Sha256::digest(&audio)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if meta["content_sha256"] != sha.as_str() {
                return problem(
                    400,
                    "invalid_content_sha256",
                    "content_sha256 does not match",
                );
            }
            let mut chunks = chunks.lock().unwrap();
            if let Some(id) = chunks.get(&sha) {
                return ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"chunk_id": id, "duplicate": true}));
            }
            let id = format!("mock-chunk-{}", chunks.len() + 1);
            chunks.insert(sha, id.clone());
            let stream = meta["stream"].as_str().unwrap_or("primary").to_owned();
            let at = meta["capture_start"]["at"]
                .as_str()
                .unwrap_or("unknown")
                .to_owned();
            println!(
                "/v1/audio {id}: {stream} at {at}, {} ms, {} bytes",
                meta["duration_ms"],
                audio.len()
            );
            if let Some(dir) = &audio_dir {
                let dir = dir.join("batch").join(&stream);
                let name = at.replace(':', "-");
                let saved = std::fs::create_dir_all(&dir)
                    .and_then(|()| std::fs::write(dir.join(format!("{name}.opus")), &audio))
                    .and_then(|()| {
                        std::fs::write(dir.join(format!("{name}.json")), meta.to_string())
                    });
                if let Err(e) = saved {
                    eprintln!("could not save {id}: {e}");
                }
            }
            ResponseTemplate::new(201)
                .set_body_json(serde_json::json!({"chunk_id": id, "duplicate": false}))
        })
        .mount(&server)
        .await;

    println!("mock gateway and runtime at {base}");
    std::future::pending::<()>().await;
}

fn problem(status: u16, code: &str, title: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(serde_json::json!({
        "code": code, "status": status, "title": title,
    }))
}

/// The `audio` bytes and the `meta` JSON of a multipart upload.
fn audio_parts(req: &Request) -> Option<(Vec<u8>, serde_json::Value)> {
    let ct = req.headers.get("content-type")?.to_str().ok()?;
    let boundary = format!("--{}", ct.split("boundary=").nth(1)?.trim_matches('"'));
    let body = &req.body[..];
    let (mut audio, mut meta) = (None, None);
    let mut rest = body;
    while let Some(start) = find(rest, boundary.as_bytes()) {
        rest = &rest[start + boundary.len()..];
        let Some(head_end) = find(rest, b"\r\n\r\n") else {
            break;
        };
        let head = String::from_utf8_lossy(&rest[..head_end]).to_string();
        let content = &rest[head_end + 4..];
        let end = find(content, format!("\r\n{boundary}").as_bytes())?;
        let content = &content[..end];
        if head.contains("name=\"audio\"") {
            audio = Some(content.to_vec());
        } else if head.contains("name=\"meta\"") {
            meta = serde_json::from_slice(content).ok();
        }
        rest = &rest[head_end + 4 + end..];
    }
    Some((audio?, meta?))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

mod stream {
    use std::collections::{HashMap, HashSet};
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use desktop_core::time::{parse_rfc3339, rfc3339};
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

    #[derive(Default)]
    struct Shared {
        /// Epoch ms each stream is stored through.
        stored: HashMap<String, i64>,
        /// Streams whose socket was already dropped on purpose.
        dropped: HashSet<String>,
        /// Upgrades answer 503 until then.
        down_until: Option<std::time::Instant>,
    }

    struct Settings {
        off: bool,
        ack_ms: i64,
        drop_after_ms: Option<i64>,
        down_ms: u64,
        dir: Option<PathBuf>,
    }

    pub async fn serve(front: TcpListener, wiremock: SocketAddr) {
        let settings = Arc::new(Settings {
            off: std::env::var("MOCK_STREAM").is_ok_and(|v| v == "off"),
            ack_ms: env_ms("MOCK_STREAM_ACK_MS").unwrap_or(5_000),
            drop_after_ms: env_ms("MOCK_STREAM_DROP_AFTER_MS"),
            down_ms: env_ms("MOCK_STREAM_DOWN_MS").unwrap_or(0) as u64,
            dir: std::env::var_os("MOCK_AUDIO_DIR").map(PathBuf::from),
        });
        let shared: Arc<Mutex<Shared>> = Arc::default();
        loop {
            let Ok((tcp, _)) = front.accept().await else {
                continue;
            };
            let settings = settings.clone();
            let shared = shared.clone();
            tokio::spawn(async move {
                if is_stream_upgrade(&tcp).await {
                    socket(tcp, settings, shared).await;
                } else if let Ok(mut upstream) = TcpStream::connect(wiremock).await {
                    let mut tcp = tcp;
                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut upstream).await;
                }
            });
        }
    }

    fn env_ms(name: &str) -> Option<i64> {
        std::env::var(name).ok()?.parse().ok()
    }

    async fn is_stream_upgrade(tcp: &TcpStream) -> bool {
        let mut buf = [0u8; 64];
        for _ in 0..50 {
            let Ok(n) = tcp.peek(&mut buf).await else {
                return false;
            };
            let line = &buf[..n];
            if n >= 24 || line.contains(&b'\n') {
                return line.starts_with(b"GET /v1/audio/stream");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    /// Bytes of the first whole Ogg page in `buf`.
    fn page_len(buf: &[u8]) -> Option<usize> {
        if buf.len() < 27 {
            return None;
        }
        let n = buf[26] as usize;
        if buf.len() < 27 + n {
            return None;
        }
        let len = 27 + n + buf[27..27 + n].iter().map(|b| *b as usize).sum::<usize>();
        (buf.len() >= len).then_some(len)
    }

    async fn socket(tcp: TcpStream, settings: Arc<Settings>, shared: Arc<Mutex<Shared>>) {
        let off = settings.off;
        let down = shared
            .lock()
            .unwrap()
            .down_until
            .is_some_and(|t| std::time::Instant::now() < t);
        let callback = move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
            let bearer = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("Bearer "));
            let status = if off {
                404
            } else if down {
                503
            } else if !bearer {
                401
            } else {
                return Ok(resp);
            };
            let mut e = ErrorResponse::new(None);
            *e.status_mut() = status.try_into().unwrap();
            Err(e)
        };
        let Ok(ws) = tokio_tungstenite::accept_hdr_async(tcp, callback).await else {
            return;
        };
        let (mut tx, mut rx) = ws.split();
        let Some(Ok(Message::Text(first))) = rx.next().await else {
            return;
        };
        let Ok(start) = serde_json::from_str::<serde_json::Value>(first.as_str()) else {
            return;
        };
        if start["type"] != "start" {
            let _ = tx
                .send(Message::text(
                    r#"{"type":"error","code":"invalid_start","detail":"expected start"}"#,
                ))
                .await;
            return;
        }
        let stream = start["stream"].as_str().unwrap_or("primary").to_owned();
        let at = start["capture_start"]["at"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let Some(capture_start) = parse_rfc3339(&at) else {
            let _ = tx
                .send(Message::text(
                    r#"{"type":"error","code":"invalid_start","detail":"bad capture_start"}"#,
                ))
                .await;
            return;
        };
        let stored = shared.lock().unwrap().stored.get(&stream).copied();
        let ready = serde_json::json!({
            "type": "ready",
            "stream_session_id": format!("mock-stream-{stream}"),
            "max_segment_ms": 30_000,
            "stored_through": stored.map(rfc3339),
            "drafts": true,
        });
        if tx.send(Message::text(ready.to_string())).await.is_err() {
            return;
        }
        println!(
            "/v1/audio/stream {stream}: socket from {at}, stored through {}",
            stored.map_or("nothing".into(), rfc3339)
        );
        let drop_after = {
            let s = shared.lock().unwrap();
            settings
                .drop_after_ms
                .filter(|_| !s.dropped.contains(&stream))
        };
        let mut file = settings.dir.as_ref().and_then(|d| {
            let dir = d.join("stream").join(&stream);
            std::fs::create_dir_all(&dir).ok()?;
            std::fs::File::create(dir.join(format!("{}.opus", at.replace(':', "-")))).ok()
        });

        let mut buf = Vec::new();
        let mut pages = 0u64;
        let mut pre_skip = 0i64;
        let mut received = 0i64;
        let mut acked = 0i64;
        let mut chunk = 0u32;
        let mut ping = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(20),
            Duration::from_secs(20),
        );
        let store = |through: i64| {
            let mut s = shared.lock().unwrap();
            let e = s.stored.entry(stream.clone()).or_insert(0);
            *e = (*e).max(capture_start + through);
        };
        loop {
            let msg = tokio::select! {
                m = rx.next() => m,
                _ = ping.tick() => {
                    if tx.send(Message::text(r#"{"type":"ping"}"#)).await.is_err() { return }
                    continue;
                }
            };
            let Some(Ok(msg)) = msg else {
                println!(
                    "/v1/audio/stream {stream}: socket gone, acked {acked} ms, unacked {} ms dropped",
                    received - acked
                );
                return;
            };
            match msg {
                Message::Binary(b) => {
                    if let Some(f) = file.as_mut() {
                        use std::io::Write;
                        let _ = f.write_all(&b);
                    }
                    buf.extend_from_slice(&b);
                    while let Some(len) = page_len(&buf) {
                        let page: Vec<u8> = buf.drain(..len).collect();
                        pages += 1;
                        if pages == 1 {
                            let body = &page[27 + page[26] as usize..];
                            if body.starts_with(b"OpusHead") && body.len() >= 12 {
                                pre_skip = i64::from(u16::from_le_bytes([body[10], body[11]]));
                            }
                            continue;
                        }
                        let granule = i64::from_le_bytes(page[6..14].try_into().unwrap());
                        if granule > 0 {
                            received = (granule - pre_skip) / 48;
                        }
                    }
                    if let Some(limit) = drop_after
                        && received >= limit
                    {
                        // Stored, but the socket dies before the ack.
                        store(received);
                        {
                            let mut s = shared.lock().unwrap();
                            s.dropped.insert(stream.clone());
                            s.down_until = Some(
                                std::time::Instant::now() + Duration::from_millis(settings.down_ms),
                            );
                        }
                        println!(
                            "/v1/audio/stream {stream}: dropping the socket on purpose, stored {acked}..{received} ms without an ack"
                        );
                        return;
                    }
                    if received - acked >= settings.ack_ms {
                        chunk += 1;
                        store(received);
                        let ack = serde_json::json!({"type": "ack", "chunk_id": format!("mock-stream-{stream}-{chunk}"), "start_ms": acked, "end_ms": received});
                        let draft = serde_json::json!({"type": "draft", "text": format!("({stream} said something from {}s to {}s)", acked / 1000, received / 1000), "start_ms": acked, "end_ms": received, "is_final": true});
                        if tx.send(Message::text(ack.to_string())).await.is_err()
                            || tx.send(Message::text(draft.to_string())).await.is_err()
                        {
                            return;
                        }
                        println!("/v1/audio/stream {stream}: stored {acked}..{received} ms");
                        acked = received;
                    }
                }
                Message::Text(t) => {
                    let Ok(m) = serde_json::from_str::<serde_json::Value>(t.as_str()) else {
                        continue;
                    };
                    match m["type"].as_str() {
                        Some("ping") => {
                            let _ = tx.send(Message::text(r#"{"type":"pong"}"#)).await;
                        }
                        Some("end") => {
                            if received > acked {
                                chunk += 1;
                                store(received);
                                let ack = serde_json::json!({"type": "ack", "chunk_id": format!("mock-stream-{stream}-{chunk}"), "start_ms": acked, "end_ms": received});
                                let _ = tx.send(Message::text(ack.to_string())).await;
                                println!(
                                    "/v1/audio/stream {stream}: stored {acked}..{received} ms"
                                );
                            }
                            let _ = tx.send(Message::text(r#"{"type":"closed"}"#)).await;
                            let _ = tx.close().await;
                            println!("/v1/audio/stream {stream}: ended");
                            return;
                        }
                        _ => {}
                    }
                }
                Message::Close(_) => return,
                _ => {}
            }
        }
    }
}
