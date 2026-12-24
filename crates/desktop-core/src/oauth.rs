//! Sign-in: OAuth 2.1 authorization code with PKCE, as a public client, with
//! the browser redirect caught on `http://127.0.0.1:<random port>/callback`
//! (RFC 8252). The token is good for one thing, `device.pair`, and is dropped
//! once the computer is paired.

use std::net::Ipv4Addr;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

use crate::http::{BadUrl, check_base_url, join};
use crate::pkce::{Pkce, random_state};

/// The one scope this app asks for.
pub const SCOPE: &str = "device.pair";

/// Shown on the gateway's consent page.
pub const CLIENT_NAME: &str = "Oz Desktop";

/// Path of the loopback redirect.
pub const REDIRECT_PATH: &str = "/callback";

/// Client id used only when a server offers no dynamic client registration.
/// Such a server must list it with a loopback redirect of
/// `http://127.0.0.1/callback`.
pub const FIXED_CLIENT_ID: &str = "oz-desktop";

/// How long the browser has to come back before sign-in gives up.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5 * 60);

const METADATA_PATH: &str = "/.well-known/oauth-authorization-server";
const MAX_REQUEST_HEAD: usize = 8 * 1024;

/// Why sign-in stopped. `Display` is written for the person signing in.
#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    #[error("{0}")]
    BadUrl(#[from] BadUrl),
    #[error("Could not reach the server: {0}")]
    Unreachable(String),
    #[error("The server's sign-in setup is not usable: {0}")]
    BadServer(String),
    #[error("This server does not offer device pairing yet.")]
    NoDevicePairing,
    #[error("Could not open a local port for the sign-in redirect: {0}")]
    Loopback(std::io::Error),
    #[error("Could not open the browser: {0}")]
    Browser(std::io::Error),
    #[error("Sign-in was cancelled in the browser.")]
    Denied,
    #[error("Sign-in failed in the browser ({0}).")]
    Refused(String),
    #[error("The sign-in reply did not match this request. Try again.")]
    StateMismatch,
    #[error("The sign-in reply came from a different server. Try again.")]
    IssuerMismatch,
    #[error("The browser did not finish sign-in in time. Try again.")]
    Timeout,
    #[error("The server did not accept the sign-in ({0}). Try again.")]
    Exchange(String),
}

/// RFC 8414 metadata: the fields this app reads.
#[derive(Debug, Clone, Deserialize)]
pub struct ServerMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default)]
    pub registration_endpoint: Option<String>,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
    #[serde(default)]
    pub code_challenge_methods_supported: Vec<String>,
}

/// A gateway access token with the `device.pair` scope. Held in memory only.
pub struct AccessToken(String);

impl AccessToken {
    pub fn new(token: impl Into<String>) -> AccessToken {
        AccessToken(token.into())
    }

    pub fn secret(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccessToken(<redacted>)")
    }
}

/// A finished sign-in: the gateway and a `device.pair` token for it.
#[derive(Debug)]
pub struct SignedIn {
    pub gateway: Url,
    pub token: AccessToken,
}

/// Signs in at `gateway` through the system browser. `open_browser` gets the
/// authorize URL; the app passes one that opens the default browser.
pub async fn sign_in(
    http: &reqwest::Client,
    gateway: &str,
    open_browser: impl FnOnce(&str) -> std::io::Result<()>,
    timeout: Duration,
) -> Result<SignedIn, SignInError> {
    let gateway = check_base_url(gateway)?;
    let meta = discover(http, &gateway).await?;
    let loopback = Loopback::bind().await.map_err(SignInError::Loopback)?;
    let redirect_uri = loopback.redirect_uri();
    let client_id = match &meta.registration_endpoint {
        Some(endpoint) => register_client(http, endpoint).await?,
        None => FIXED_CLIENT_ID.to_owned(),
    };
    let pkce = Pkce::new();
    let state = random_state();
    let url = authorize_url(&meta, &client_id, &redirect_uri, &pkce.challenge, &state)?;
    open_browser(&url).map_err(SignInError::Browser)?;
    let code = loopback.wait(&state, &meta.issuer, timeout).await?;
    let token = exchange_code(
        http,
        &meta,
        &client_id,
        &code,
        &pkce.verifier,
        &redirect_uri,
    )
    .await?;
    Ok(SignedIn { gateway, token })
}

/// Reads the gateway's authorization server metadata and checks it can do
/// what this app needs.
pub async fn discover(
    http: &reqwest::Client,
    gateway: &Url,
) -> Result<ServerMetadata, SignInError> {
    let res = http
        .get(join(gateway, METADATA_PATH))
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| SignInError::Unreachable(e.without_url().to_string()))?;
    if !res.status().is_success() {
        return Err(SignInError::BadServer(format!(
            "metadata answered HTTP {}",
            res.status().as_u16()
        )));
    }
    let meta: ServerMetadata = res
        .json()
        .await
        .map_err(|_| SignInError::BadServer("metadata is not valid JSON".into()))?;
    for endpoint in [&meta.authorization_endpoint, &meta.token_endpoint]
        .into_iter()
        .chain(meta.registration_endpoint.as_ref())
    {
        check_base_url(endpoint).map_err(|e| SignInError::BadServer(e.0))?;
    }
    if !meta.code_challenge_methods_supported.is_empty()
        && !meta
            .code_challenge_methods_supported
            .iter()
            .any(|m| m == "S256")
    {
        return Err(SignInError::BadServer("PKCE S256 is not supported".into()));
    }
    if !meta.scopes_supported.is_empty() && !meta.scopes_supported.iter().any(|s| s == SCOPE) {
        return Err(SignInError::NoDevicePairing);
    }
    Ok(meta)
}

/// Dynamic client registration (RFC 7591) as a public native client. The
/// redirect is registered without a port: loopback ports are matched loosely
/// (RFC 8252 section 7.3), and this app picks a new one each time.
pub async fn register_client(
    http: &reqwest::Client,
    endpoint: &str,
) -> Result<String, SignInError> {
    #[derive(Deserialize)]
    struct Registered {
        client_id: String,
    }
    let body = serde_json::json!({
        "client_name": CLIENT_NAME,
        "redirect_uris": [format!("http://127.0.0.1{REDIRECT_PATH}")],
        "grant_types": ["authorization_code"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    let res = http
        .post(endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|e| SignInError::Unreachable(e.without_url().to_string()))?;
    if !res.status().is_success() {
        return Err(SignInError::BadServer(format!(
            "client registration answered HTTP {}",
            res.status().as_u16()
        )));
    }
    let registered: Registered = res
        .json()
        .await
        .map_err(|_| SignInError::BadServer("client registration reply is not valid".into()))?;
    Ok(registered.client_id)
}

/// The URL the browser opens.
pub fn authorize_url(
    meta: &ServerMetadata,
    client_id: &str,
    redirect_uri: &str,
    challenge: &str,
    state: &str,
) -> Result<String, SignInError> {
    let mut url = Url::parse(&meta.authorization_endpoint)
        .map_err(|_| SignInError::BadServer("authorize endpoint is not a URL".into()))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("scope", SCOPE)
        .append_pair("state", state)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256");
    Ok(url.into())
}

/// Trades the code for an access token.
pub async fn exchange_code(
    http: &reqwest::Client,
    meta: &ServerMetadata,
    client_id: &str,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<AccessToken, SignInError> {
    #[derive(Deserialize)]
    struct TokenResponse {
        access_token: String,
        #[serde(default)]
        scope: Option<String>,
    }
    #[derive(Deserialize)]
    struct TokenError {
        error: String,
    }
    let res = http
        .post(&meta.token_endpoint)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", client_id),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .map_err(|e| SignInError::Unreachable(e.without_url().to_string()))?;
    let status = res.status();
    let raw = res
        .bytes()
        .await
        .map_err(|e| SignInError::Unreachable(e.without_url().to_string()))?;
    if !status.is_success() {
        let reason = serde_json::from_slice::<TokenError>(&raw)
            .map(|e| e.error)
            .unwrap_or_else(|_| format!("HTTP {}", status.as_u16()));
        return Err(SignInError::Exchange(reason));
    }
    let token: TokenResponse = serde_json::from_slice(&raw)
        .map_err(|_| SignInError::Exchange("the token reply is not valid".into()))?;
    if let Some(scope) = &token.scope
        && !scope.split_whitespace().any(|s| s == SCOPE)
    {
        return Err(SignInError::NoDevicePairing);
    }
    Ok(AccessToken(token.access_token))
}

/// The loopback listener the browser is redirected to.
pub struct Loopback {
    listener: TcpListener,
    port: u16,
}

/// What one request to the loopback listener means.
#[derive(Debug, PartialEq, Eq)]
pub enum Callback {
    /// Not the redirect (a favicon, a stray request). Keep waiting.
    Ignore,
    /// The authorization code.
    Code(String),
    /// The redirect, carrying a failure.
    Failed(CallbackError),
}

/// A redirect that ended sign-in without a code.
#[derive(Debug, PartialEq, Eq)]
pub enum CallbackError {
    StateMismatch,
    IssuerMismatch,
    Denied,
    Refused(String),
}

impl From<CallbackError> for SignInError {
    fn from(e: CallbackError) -> Self {
        match e {
            CallbackError::StateMismatch => SignInError::StateMismatch,
            CallbackError::IssuerMismatch => SignInError::IssuerMismatch,
            CallbackError::Denied => SignInError::Denied,
            CallbackError::Refused(reason) => SignInError::Refused(reason),
        }
    }
}

impl Loopback {
    /// Listens on `127.0.0.1` on a port the OS picks.
    pub async fn bind() -> std::io::Result<Loopback> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        Ok(Loopback { listener, port })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The `redirect_uri` for this listener.
    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}{REDIRECT_PATH}", self.port)
    }

    /// Waits for the browser to come back, answers it with a short page, and
    /// returns the code. Requests to other paths get a 404 and are ignored.
    pub async fn wait(
        self,
        expected_state: &str,
        expected_issuer: &str,
        timeout: Duration,
    ) -> Result<String, SignInError> {
        let accept_loop = async {
            loop {
                let Ok((mut stream, _)) = self.listener.accept().await else {
                    continue;
                };
                let Some(target) = read_request_target(&mut stream).await else {
                    continue;
                };
                let outcome = parse_callback(&target, expected_state, expected_issuer);
                respond(stream, &outcome).await;
                match outcome {
                    Callback::Ignore => continue,
                    Callback::Code(code) => return Ok(code),
                    Callback::Failed(e) => return Err(SignInError::from(e)),
                }
            }
        };
        tokio::time::timeout(timeout, accept_loop)
            .await
            .unwrap_or(Err(SignInError::Timeout))
    }
}

/// Reads the request head and returns the request target of a `GET`.
async fn read_request_target(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::with_capacity(1024);
    let mut buf = [0u8; 1024];
    let read = async {
        loop {
            let n = stream.read(&mut buf).await.ok()?;
            if n == 0 {
                return None;
            }
            head.extend_from_slice(&buf[..n]);
            if head.windows(4).any(|w| w == b"\r\n\r\n") || head.len() >= MAX_REQUEST_HEAD {
                return Some(());
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), read)
        .await
        .ok()??;
    let line = head.split(|&b| b == b'\r').next()?;
    let line = std::str::from_utf8(line).ok()?;
    let mut parts = line.split(' ');
    let (method, target) = (parts.next()?, parts.next()?);
    (method == "GET").then(|| target.to_owned())
}

/// Reads one request target. The state is checked before anything else, so a
/// request that was not started by this app is refused whatever it carries.
pub fn parse_callback(target: &str, expected_state: &str, expected_issuer: &str) -> Callback {
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        return Callback::Ignore;
    };
    if url.path() != REDIRECT_PATH {
        return Callback::Ignore;
    }
    let param = |name: &str| {
        url.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    if param("state").as_deref() != Some(expected_state) {
        return Callback::Failed(CallbackError::StateMismatch);
    }
    // RFC 9207: when the server names itself, it must be the one we asked.
    if let Some(iss) = param("iss")
        && iss.trim_end_matches('/') != expected_issuer.trim_end_matches('/')
    {
        return Callback::Failed(CallbackError::IssuerMismatch);
    }
    if let Some(error) = param("error") {
        return Callback::Failed(if error == "access_denied" {
            CallbackError::Denied
        } else {
            CallbackError::Refused(error)
        });
    }
    match param("code") {
        Some(code) if !code.is_empty() => Callback::Code(code),
        _ => Callback::Failed(CallbackError::Refused("no code".into())),
    }
}

async fn respond(mut stream: TcpStream, outcome: &Callback) {
    let (status, message) = match outcome {
        Callback::Ignore => ("404 Not Found", "Not found."),
        Callback::Code(_) => (
            "200 OK",
            "You are signed in. You can close this tab and go back to Oz Desktop.",
        ),
        Callback::Failed(_) => (
            "400 Bad Request",
            "Sign-in did not finish. Go back to Oz Desktop to try again.",
        ),
    };
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Oz Desktop</title></head>\
         <body style=\"font-family:system-ui,sans-serif;margin:3rem\"><p>{message}</p></body></html>"
    );
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    // The browser may already be gone; the outcome stands either way.
    if let Err(e) = stream.write_all(reply.as_bytes()).await {
        log::debug!("loopback reply not sent: {e}");
    }
    let _ = stream.shutdown().await;
    // Drain anything left so the browser does not see a reset.
    let mut sink = [0u8; 256];
    let _ = tokio::time::timeout(Duration::from_millis(50), stream.read(&mut sink)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISS: &str = "https://gateway.example.test";

    #[test]
    fn code_with_matching_state() {
        assert_eq!(
            parse_callback(
                "/callback?code=THISISAFAKECODE&state=s1&iss=https%3A%2F%2Fgateway.example.test",
                "s1",
                ISS
            ),
            Callback::Code("THISISAFAKECODE".into())
        );
        // iss is optional.
        assert_eq!(
            parse_callback("/callback?code=c&state=s1", "s1", ISS),
            Callback::Code("c".into())
        );
    }

    #[test]
    fn state_mismatch_wins_over_everything() {
        for target in [
            "/callback?code=c&state=other",
            "/callback?code=c",
            "/callback?error=access_denied&state=other",
        ] {
            assert_eq!(
                parse_callback(target, "s1", ISS),
                Callback::Failed(CallbackError::StateMismatch),
                "{target}"
            );
        }
    }

    #[test]
    fn denial_and_other_errors() {
        assert_eq!(
            parse_callback("/callback?error=access_denied&state=s1", "s1", ISS),
            Callback::Failed(CallbackError::Denied)
        );
        assert_eq!(
            parse_callback("/callback?error=server_error&state=s1", "s1", ISS),
            Callback::Failed(CallbackError::Refused("server_error".into()))
        );
    }

    #[test]
    fn issuer_must_match() {
        assert_eq!(
            parse_callback(
                "/callback?code=c&state=s1&iss=https%3A%2F%2Fother.example.test",
                "s1",
                ISS
            ),
            Callback::Failed(CallbackError::IssuerMismatch)
        );
    }

    #[test]
    fn other_paths_are_ignored() {
        assert_eq!(parse_callback("/favicon.ico", "s1", ISS), Callback::Ignore);
        assert_eq!(parse_callback("/", "s1", ISS), Callback::Ignore);
    }

    #[test]
    fn authorize_url_has_pkce_and_one_scope() {
        let meta = ServerMetadata {
            issuer: ISS.into(),
            authorization_endpoint: format!("{ISS}/oauth/authorize"),
            token_endpoint: format!("{ISS}/oauth/token"),
            registration_endpoint: None,
            scopes_supported: vec![],
            code_challenge_methods_supported: vec![],
        };
        let url = authorize_url(
            &meta,
            "client-1",
            "http://127.0.0.1:5/callback",
            "chal",
            "st",
        )
        .unwrap();
        let url = Url::parse(&url).unwrap();
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["client_id"], "client-1");
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:5/callback");
        assert_eq!(q["scope"], "device.pair");
        assert_eq!(q["state"], "st");
        assert_eq!(q["code_challenge"], "chal");
        assert_eq!(q["code_challenge_method"], "S256");
    }
}
