//! Sign-in against a mock gateway. The "browser" is a closure that follows the
//! authorize URL straight to the loopback redirect.

use std::time::Duration;

use desktop_core::oauth::{self, SignInError};
use desktop_core::pkce::challenge_for;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const CODE: &str = "THISISAFAKEAUTHORIZATIONCODE";
const ACCESS: &str = "THISISAFAKEGATEWAYACCESSTOKEN";

async fn gateway(scopes: &[&str]) -> MockServer {
    let server = MockServer::start().await;
    let base = server.uri();
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/oauth/authorize"),
            "token_endpoint": format!("{base}/oauth/token"),
            "registration_endpoint": format!("{base}/oauth/register"),
            "scopes_supported": scopes,
            "code_challenge_methods_supported": ["S256"],
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/register"))
        .and(body_string_contains("http://127.0.0.1/callback"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "client_id": "client-test-1",
            "redirect_uris": ["http://127.0.0.1/callback"],
            "token_endpoint_auth_method": "none",
        })))
        .mount(&server)
        .await;
    server
}

/// Sends a GET to the loopback, like a browser following the redirect.
fn visit(url: String) {
    tokio::spawn(async move {
        let url = Url::parse(&url).unwrap();
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", url.port().unwrap()))
            .await
            .unwrap();
        let target = match url.query() {
            Some(q) => format!("{}?{q}", url.path()),
            None => url.path().to_owned(),
        };
        stream
            .write_all(format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut reply = String::new();
        let _ = stream.read_to_string(&mut reply).await;
    });
}

fn query(url: &str) -> std::collections::HashMap<String, String> {
    Url::parse(url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

#[tokio::test]
async fn signs_in_with_pkce_and_only_device_pair() {
    let server = gateway(&["read", "device.pair"]).await;
    let issuer = server.uri();
    // The token endpoint checks the verifier against the challenge the
    // browser saw, like the gateway does.
    let seen_challenge = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let challenge_for_token = seen_challenge.clone();
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(move |req: &Request| {
            let form: std::collections::HashMap<String, String> =
                url::form_urlencoded::parse(&req.body)
                    .into_owned()
                    .collect();
            let ok = form["grant_type"] == "authorization_code"
                && form["code"] == CODE
                && form["client_id"] == "client-test-1"
                && form["redirect_uri"].starts_with("http://127.0.0.1:")
                && challenge_for(&form["code_verifier"]) == *challenge_for_token.lock().unwrap();
            if ok {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "access_token": ACCESS,
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "refresh_token": "THISISAFAKEREFRESHTOKEN",
                    "scope": "device.pair",
                }))
            } else {
                ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({"error": "invalid_grant"}))
            }
        })
        .mount(&server)
        .await;

    let http = desktop_core::http::client();
    let signed_in = oauth::sign_in(
        &http,
        &server.uri(),
        |authorize| {
            let q = query(authorize);
            assert_eq!(q["scope"], "device.pair");
            assert_eq!(q["code_challenge_method"], "S256");
            assert_eq!(q["client_id"], "client-test-1");
            *seen_challenge.lock().unwrap() = q["code_challenge"].clone();
            let mut back = Url::parse(&q["redirect_uri"]).unwrap();
            back.query_pairs_mut()
                .append_pair("code", CODE)
                .append_pair("state", &q["state"])
                .append_pair("iss", &issuer);
            visit(back.into());
            Ok(())
        },
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(signed_in.token.secret(), ACCESS);
    assert!(!format!("{signed_in:?}").contains(ACCESS));
}

#[tokio::test]
async fn denial_in_the_browser() {
    let server = gateway(&["read", "device.pair"]).await;
    let err = oauth::sign_in(
        &desktop_core::http::client(),
        &server.uri(),
        |authorize| {
            let q = query(authorize);
            let mut back = Url::parse(&q["redirect_uri"]).unwrap();
            back.query_pairs_mut()
                .append_pair("error", "access_denied")
                .append_pair("state", &q["state"]);
            visit(back.into());
            Ok(())
        },
        Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, SignInError::Denied), "{err:?}");
}

#[tokio::test]
async fn state_mismatch_is_refused() {
    let server = gateway(&["read", "device.pair"]).await;
    let err = oauth::sign_in(
        &desktop_core::http::client(),
        &server.uri(),
        |authorize| {
            let q = query(authorize);
            let mut back = Url::parse(&q["redirect_uri"]).unwrap();
            back.query_pairs_mut()
                .append_pair("code", CODE)
                .append_pair("state", "THISISNOTTHESTATEWESENT");
            visit(back.into());
            Ok(())
        },
        Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, SignInError::StateMismatch), "{err:?}");
}

#[tokio::test]
async fn times_out_when_the_browser_never_comes_back() {
    let server = gateway(&["read", "device.pair"]).await;
    let err = oauth::sign_in(
        &desktop_core::http::client(),
        &server.uri(),
        |_| Ok(()),
        Duration::from_millis(200),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, SignInError::Timeout), "{err:?}");
}

#[tokio::test]
async fn stray_requests_do_not_end_sign_in() {
    let server = gateway(&["read", "device.pair"]).await;
    let err = oauth::sign_in(
        &desktop_core::http::client(),
        &server.uri(),
        |authorize| {
            let q = query(authorize);
            let mut stray = Url::parse(&q["redirect_uri"]).unwrap();
            stray.set_path("/favicon.ico");
            visit(stray.into());
            Ok(())
        },
        Duration::from_millis(500),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, SignInError::Timeout), "{err:?}");
}

#[tokio::test]
async fn server_without_device_pair_is_refused_before_the_browser() {
    let server = gateway(&["read"]).await;
    let err = oauth::sign_in(
        &desktop_core::http::client(),
        &server.uri(),
        |_| panic!("browser opened"),
        Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, SignInError::NoDevicePairing), "{err:?}");
}

#[tokio::test]
async fn plain_http_off_loopback_is_refused() {
    let err = oauth::sign_in(
        &desktop_core::http::client(),
        "http://gateway.example.test",
        |_| panic!("browser opened"),
        Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, SignInError::BadUrl(_)), "{err:?}");
}
