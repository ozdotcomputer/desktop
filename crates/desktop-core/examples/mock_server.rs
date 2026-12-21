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
//! errors, and `MOCK_HEARTBEAT=removed` to answer heartbeats with 401.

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

    println!("mock gateway and runtime at {base}");
    std::future::pending::<()>().await;
}
