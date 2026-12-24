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

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

#[tokio::main]
async fn main() {
    let server = MockServer::start().await;
    let base = server.uri();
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
