//! Heartbeat through oz-sdk against a mock runtime.

use desktop_core::config::{Config, ConfigStore, PairedDevice};
use desktop_core::device;
use desktop_core::heartbeat::{self, Beat};
use desktop_core::secrets::{MemoryStore, SecretStore};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const DEVICE_TOKEN: &str = "ozd_THISISAVERYOBVIOUSFAKEDEVICETOKEN";

fn paired_setup(name: &str, runtime: &MockServer) -> (MemoryStore, ConfigStore) {
    let dir = std::env::temp_dir().join(format!(
        "oz-desktop-heartbeat-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let config = ConfigStore::new(dir.join("config.json"));
    config
        .save(&Config {
            server_url: Some("https://gateway.example.test".into()),
            device: Some(PairedDevice {
                device_base_url: runtime.uri(),
                runtime_id: "runtime-test-1".into(),
                hostname: "test-laptop".into(),
                name: "Test laptop".into(),
                device_id: None,
            }),
        })
        .unwrap();
    let secrets = MemoryStore::new();
    secrets.set(DEVICE_TOKEN).unwrap();
    (secrets, config)
}

#[tokio::test]
async fn ok_heartbeat_records_the_device_id() {
    let runtime = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/v1/device/heartbeat"))
        .and(header(
            "authorization",
            format!("Bearer {DEVICE_TOKEN}").as_str(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "device_id": "device-test-1",
            "hostname": "test-laptop",
            "last_seen_at": "2026-12-21T12:00:00.000Z",
        })))
        .expect(1)
        .mount(&runtime)
        .await;
    let (secrets, config) = paired_setup("ok", &runtime);
    let paired = device::load(&secrets, &config).unwrap().unwrap();
    let beat = heartbeat::beat(&paired.client().unwrap()).await;
    let Beat::Ok(accepted) = &beat else {
        panic!("{beat:?}")
    };
    assert_eq!(beat.next_in(), Some(heartbeat::INTERVAL));
    device::remember_device_id(&config, &accepted.device_id).unwrap();
    assert_eq!(
        config.load().unwrap().device.unwrap().device_id.as_deref(),
        Some("device-test-1")
    );
}

#[tokio::test]
async fn unauthorized_means_removed_and_clears_the_pairing() {
    let runtime = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/v1/device/heartbeat"))
        .respond_with(
            ResponseTemplate::new(401)
                .insert_header("content-type", "application/problem+json")
                .set_body_json(serde_json::json!({
                    "type": "about:blank",
                    "code": "unauthorized",
                    "status": 401,
                    "title": "Unauthorized",
                })),
        )
        .mount(&runtime)
        .await;
    let (secrets, config) = paired_setup("removed", &runtime);
    let paired = device::load(&secrets, &config).unwrap().unwrap();
    let beat = heartbeat::beat(&paired.client().unwrap()).await;
    assert!(matches!(beat, Beat::Removed), "{beat:?}");
    assert_eq!(beat.next_in(), None);

    device::forget(&secrets, &config).unwrap();
    assert_eq!(secrets.get().unwrap(), None);
    let after = config.load().unwrap();
    assert_eq!(after.device, None);
    assert_eq!(
        after.server_url.as_deref(),
        Some("https://gateway.example.test")
    );
    assert!(device::load(&secrets, &config).unwrap().is_none());
}

#[tokio::test]
async fn server_errors_are_offline_and_retried() {
    let runtime = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/v1/device/heartbeat"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&runtime)
        .await;
    let (secrets, config) = paired_setup("offline", &runtime);
    let paired = device::load(&secrets, &config).unwrap().unwrap();
    let beat = heartbeat::beat(&paired.client().unwrap()).await;
    assert!(matches!(beat, Beat::Offline(_)), "{beat:?}");
    assert_eq!(beat.next_in(), Some(heartbeat::RETRY));
}

#[tokio::test]
async fn unreachable_runtime_is_offline() {
    // Bind and drop a listener so the port refuses connections.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let client = oz_sdk::Client::new(&format!("http://127.0.0.1:{port}"), DEVICE_TOKEN).unwrap();
    let beat = heartbeat::beat(&client).await;
    assert!(matches!(beat, Beat::Offline(_)), "{beat:?}");
}
