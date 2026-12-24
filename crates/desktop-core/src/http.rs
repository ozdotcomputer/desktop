//! The HTTP client and URL rules shared by sign-in and pairing.

use std::net::IpAddr;
use std::time::Duration;

use url::Url;

use crate::USER_AGENT;

const TIMEOUT: Duration = Duration::from_secs(30);

/// A client for the gateway and the pairing claim. It sends only the
/// `desktop/<version>` user agent and never follows redirects, so a bearer
/// token or a pairing code cannot be carried to another host.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        // Fails only when the TLS backend cannot start, which is a broken build.
        .expect("HTTP client builds")
}

/// A URL that was refused before anything was sent to it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct BadUrl(pub String);

/// Parses a server URL and refuses anything but https, except on loopback, so
/// tokens and pairing codes never cross a network in the clear. The result has
/// no trailing slash on its path.
pub fn check_base_url(raw: &str) -> Result<Url, BadUrl> {
    let trimmed = raw.trim().trim_end_matches('/');
    let bad = || BadUrl(format!("\"{}\" is not a full https URL", raw.trim()));
    let url = Url::parse(trimmed).map_err(|_| bad())?;
    let Some(host) = url.host_str() else {
        return Err(bad());
    };
    if url.query().is_some() || url.fragment().is_some() {
        return Err(bad());
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" if is_loopback(host) => Ok(url),
        "http" => Err(BadUrl(format!(
            "\"{}\" must use https (http is allowed only for localhost)",
            raw.trim()
        ))),
        _ => Err(bad()),
    }
}

/// `base` joined with an absolute `path`, keeping any path `base` already has.
pub fn join(base: &Url, path: &str) -> String {
    format!("{}{}", base.as_str().trim_end_matches('/'), path)
}

fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_or_loopback_only() {
        for bad in [
            "",
            "gateway.example.test",
            "http://gateway.example.test",
            "ftp://gateway.example.test",
            "https://gateway.example.test/?x=1",
        ] {
            assert!(check_base_url(bad).is_err(), "accepted {bad:?}");
        }
        for good in [
            "https://gateway.example.test",
            "https://gateway.example.test/",
            "http://localhost:8080",
            "http://127.0.0.1:9",
            "http://[::1]:9",
        ] {
            assert!(check_base_url(good).is_ok(), "refused {good:?}");
        }
    }

    #[test]
    fn join_keeps_base_path() {
        let base = check_base_url("https://runtime.example.test/prefix/").unwrap();
        assert_eq!(
            join(&base, "/device-pairing/claim"),
            "https://runtime.example.test/prefix/device-pairing/claim"
        );
        let root = check_base_url("https://runtime.example.test").unwrap();
        assert_eq!(join(&root, "/x"), "https://runtime.example.test/x");
    }
}
