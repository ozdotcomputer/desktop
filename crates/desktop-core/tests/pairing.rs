//! Pairing against a mock gateway and a mock runtime.

use desktop_core::config::ConfigStore;
use desktop_core::device;
use desktop_core::oauth::{AccessToken, SignedIn};
use desktop_core::pairing::PairError;
use desktop_core::secrets::{MemoryStore, SecretStore};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ACCESS: &str = "THISISAFAKEGATEWAYACCESSTOKEN";
const DEVICE_TOKEN: &str = "ozd_THISISAVERYOBVIOUSFAKEDEVICETOKEN";
const PAIR_CODE: &str = "TEST-CODE-0000";
const HOST: &str = "test-laptop";

struct Servers {
    gateway: MockServer,
    runtime: MockServer,
}

async fn servers() -> Servers {
    Servers {
        gateway: MockServer::start().await,
        runtime: MockServer::start().await,
    }
}

impl Servers {
    async fn mint_ok(&self) {
        Mock::given(method("POST"))
            .and(path("/device/pairing-codes"))
            .and(header("authorization", format!("Bearer {ACCESS}").as_str()))
            .and(body_json(
                serde_json::json!({"name": "Test laptop", "hostname": HOST}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "code": PAIR_CODE,
                "expires_at": "2026-12-21T12:30:00.000Z",
                "hostname": HOST,
                "runtime_id": "runtime-test-1",
                "device_base_url": self.runtime.uri(),
            })))
            .expect(1)
            .mount(&self.gateway)
            .await;
    }

    fn signed_in(&self) -> SignedIn {
        SignedIn {
            gateway: url::Url::parse(&self.gateway.uri()).unwrap(),
            token: AccessToken::new(ACCESS),
        }
    }
}

fn temp_config(name: &str) -> ConfigStore {
    let dir =
        std::env::temp_dir().join(format!("oz-desktop-pairing-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    ConfigStore::new(dir.join("config.json"))
}

#[tokio::test]
async fn pairs_and_keeps_the_token_in_the_keychain_only() {
    let s = servers().await;
    s.mint_ok().await;
    Mock::given(method("POST"))
        .and(path("/device-pairing/claim"))
        .and(body_json(
            serde_json::json!({"code": PAIR_CODE, "hostname": HOST}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "secret": DEVICE_TOKEN,
            "runtime_id": "runtime-test-1",
            "hostname": HOST,
        })))
        .expect(1)
        .mount(&s.runtime)
        .await;

    let secrets = MemoryStore::new();
    let config = temp_config("happy");
    let paired = device::pair(
        &desktop_core::http::client(),
        s.signed_in(),
        "Test laptop",
        HOST,
        &secrets,
        &config,
    )
    .await
    .unwrap();

    assert_eq!(secrets.get().unwrap().as_deref(), Some(DEVICE_TOKEN));
    let saved = config.load().unwrap().device.unwrap();
    assert_eq!(saved.device_base_url, s.runtime.uri());
    assert_eq!(saved.runtime_id, "runtime-test-1");
    assert_eq!(saved.hostname, HOST);
    assert_eq!(saved.name, "Test laptop");
    assert_eq!(paired.device, saved);
    let on_disk = std::fs::read_to_string(config.path()).unwrap();
    assert!(
        !on_disk.contains(DEVICE_TOKEN),
        "token written to the config file"
    );
    assert!(
        !on_disk.contains(ACCESS),
        "OAuth token written to the config file"
    );

    let loaded = device::load(&secrets, &config).unwrap().unwrap();
    assert_eq!(loaded.token, DEVICE_TOKEN);
}

#[tokio::test]
async fn hostname_taken_at_mint() {
    let s = servers().await;
    Mock::given(method("POST"))
        .and(path("/device/pairing-codes"))
        .respond_with(
            ResponseTemplate::new(409)
                .set_body_json(serde_json::json!({"ok": false, "error": "hostname_taken"})),
        )
        .mount(&s.gateway)
        .await;
    let secrets = MemoryStore::new();
    let config = temp_config("taken-mint");
    let err = device::pair(
        &desktop_core::http::client(),
        s.signed_in(),
        "Test laptop",
        HOST,
        &secrets,
        &config,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&err, PairError::HostnameTaken(h) if h == HOST),
        "{err:?}"
    );
    assert!(
        err.to_string()
            .contains("already uses the host name \"test-laptop\"")
    );
    assert_eq!(secrets.get().unwrap(), None);
    assert_eq!(config.load().unwrap().device, None);
}

#[tokio::test]
async fn hostname_taken_at_claim() {
    let s = servers().await;
    s.mint_ok().await;
    Mock::given(method("POST"))
        .and(path("/device-pairing/claim"))
        .respond_with(
            ResponseTemplate::new(409)
                .set_body_json(serde_json::json!({"ok": false, "error": "hostname_taken"})),
        )
        .mount(&s.runtime)
        .await;
    let secrets = MemoryStore::new();
    let err = device::pair(
        &desktop_core::http::client(),
        s.signed_in(),
        "Test laptop",
        HOST,
        &secrets,
        &temp_config("taken-claim"),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, PairError::HostnameTaken(_)), "{err:?}");
    assert_eq!(secrets.get().unwrap(), None);
}

#[tokio::test]
async fn expired_code() {
    let s = servers().await;
    s.mint_ok().await;
    Mock::given(method("POST"))
        .and(path("/device-pairing/claim"))
        .respond_with(
            ResponseTemplate::new(404).set_body_json(
                serde_json::json!({"ok": false, "error": "invalid_or_expired_code"}),
            ),
        )
        .mount(&s.runtime)
        .await;
    let secrets = MemoryStore::new();
    let config = temp_config("expired");
    let err = device::pair(
        &desktop_core::http::client(),
        s.signed_in(),
        "Test laptop",
        HOST,
        &secrets,
        &config,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, PairError::CodeExpired), "{err:?}");
    assert_eq!(secrets.get().unwrap(), None);
    assert_eq!(config.load().unwrap().device, None);
}

#[tokio::test]
async fn rate_limited_claim_reports_the_wait() {
    let s = servers().await;
    s.mint_ok().await;
    Mock::given(method("POST"))
        .and(path("/device-pairing/claim"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "900")
                .set_body_json(serde_json::json!({"ok": false, "error": "too_many_attempts"})),
        )
        .mount(&s.runtime)
        .await;
    let err = device::pair(
        &desktop_core::http::client(),
        s.signed_in(),
        "Test laptop",
        HOST,
        &MemoryStore::new(),
        &temp_config("rate"),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            PairError::TooManyAttempts {
                retry_after_secs: 900
            }
        ),
        "{err:?}"
    );
    assert!(err.to_string().contains("15 minutes"));
}

#[tokio::test]
async fn expired_sign_in_and_missing_scope() {
    let s = servers().await;
    Mock::given(method("POST"))
        .and(path("/device/pairing-codes"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(serde_json::json!({"error": "unauthorized"})),
        )
        .up_to_n_times(1)
        .mount(&s.gateway)
        .await;
    Mock::given(method("POST"))
        .and(path("/device/pairing-codes"))
        .respond_with(
            ResponseTemplate::new(403)
                .set_body_json(serde_json::json!({"error": "insufficient_scope"})),
        )
        .mount(&s.gateway)
        .await;
    let http = desktop_core::http::client();
    let config = temp_config("auth");
    let err = device::pair(&http, s.signed_in(), "", HOST, &MemoryStore::new(), &config)
        .await
        .unwrap_err();
    assert!(matches!(err, PairError::SignInExpired), "{err:?}");
    let err = device::pair(&http, s.signed_in(), "", HOST, &MemoryStore::new(), &config)
        .await
        .unwrap_err();
    assert!(matches!(err, PairError::NotAllowed(_)), "{err:?}");
}

#[tokio::test]
async fn device_base_url_must_be_https() {
    let s = servers().await;
    Mock::given(method("POST"))
        .and(path("/device/pairing-codes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "code": PAIR_CODE,
            "expires_at": "2026-12-21T12:30:00.000Z",
            "hostname": HOST,
            "runtime_id": "runtime-test-1",
            "device_base_url": "http://runtime.example.test",
        })))
        .mount(&s.gateway)
        .await;
    let err = device::pair(
        &desktop_core::http::client(),
        s.signed_in(),
        "Test laptop",
        HOST,
        &MemoryStore::new(),
        &temp_config("plain-http"),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, PairError::BadUrl(_)), "{err:?}");
}
