//! Rustorrent API client for submitting torrents.

use anyhow::{Context, Result};
use serde::Deserialize;

/// Response from the Rustorrent add-torrent endpoint.
#[derive(Debug, Deserialize)]
pub struct AddTorrentResponse {
    pub info_hash: Option<String>,
    pub message: Option<String>,
}

/// Submit a .torrent file to the Rustorrent API with a category.
pub async fn submit_torrent(
    client: &reqwest::Client,
    api_url: &str,
    torrent_bytes: Vec<u8>,
    category: &str,
) -> Result<AddTorrentResponse> {
    let torrent_part = reqwest::multipart::Part::bytes(torrent_bytes)
        .file_name("torrent.torrent")
        .mime_str("application/x-bittorrent")?;

    let form = reqwest::multipart::Form::new()
        .part("torrent", torrent_part)
        .text("category", category.to_string());

    let url = format!("{}/api/torrents", api_url.trim_end_matches('/'));

    let resp = client
        .post(&url)
        .multipart(form)
        .send()
        .await
        .with_context(|| format!("Failed to submit torrent to {}", url))?;

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();

    if status.is_success() {
        let parsed: AddTorrentResponse = serde_json::from_str(&body)
            .unwrap_or(AddTorrentResponse {
                info_hash: None,
                message: Some(body),
            });
        Ok(parsed)
    } else if status.as_u16() == 409 {
        // Conflict = already added, not a fatal error
        tracing::debug!("Torrent already exists in Rustorrent: {}", body);
        Ok(AddTorrentResponse {
            info_hash: None,
            message: Some("Already exists".to_string()),
        })
    } else {
        anyhow::bail!("API returned HTTP {}: {}", status, body);
    }
}

/// Check if the Rustorrent API is reachable.
pub async fn health_check(client: &reqwest::Client, api_url: &str) -> bool {
    let url = format!("{}/api/stats", api_url.trim_end_matches('/'));
    client.get(&url).send().await.map(|r| r.status().is_success()).unwrap_or(false)
}

/// Ensure the client has a valid session cookie.
///
/// Tries a lightweight authenticated endpoint first; if that returns
/// 401 it performs a fresh login.  The cookie jar on the `Client`
/// keeps the session across subsequent requests.
pub async fn ensure_authenticated(client: &reqwest::Client, api_url: &str, password: &str) {
    let base = api_url.trim_end_matches('/');

    // Quick probe — if we already have a valid cookie this succeeds
    let probe_url = format!("{}/api/auth/status", base);
    if let Ok(resp) = client.get(&probe_url).send().await {
        if resp.status().is_success() {
            return;
        }
    }

    // Need to login
    let login_url = format!("{}/api/login", base);
    match client
        .post(&login_url)
        .json(&serde_json::json!({ "password": password }))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            tracing::debug!("Authenticated with Rustorrent API");
        }
        Ok(resp) => {
            tracing::warn!(
                "API login failed (HTTP {})",
                resp.status()
            );
        }
        Err(e) => {
            tracing::warn!("API login request failed: {:#}", e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn submit_torrent_errors_on_a_non_2xx_non_409_response() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/torrents"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;

        let client = reqwest::Client::new();
        let err = submit_torrent(&client, &server.uri(), b"data".to_vec(), "Anime")
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("API returned HTTP 500"), "unexpected error: {}", msg);
        assert!(msg.contains("boom"), "the server's body must be surfaced: {}", msg);
    }

    #[tokio::test]
    async fn submit_torrent_treats_409_as_success() {
        // A 409 means the torrent is already in Rustorrent — the RSS scanner
        // must treat that as a benign duplicate, not a delivery failure.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/torrents"))
            .respond_with(ResponseTemplate::new(409).set_body_string("already added"))
            .mount(&server)
            .await;

        let client = reqwest::Client::new();
        let resp = submit_torrent(&client, &server.uri(), b"data".to_vec(), "Anime")
            .await
            .expect("409 must not be an error");
        assert_eq!(resp.message.as_deref(), Some("Already exists"));
        assert!(resp.info_hash.is_none());
    }

    #[tokio::test]
    async fn submit_torrent_falls_back_to_the_raw_body_when_success_is_not_json() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/torrents"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>proxy</html>"))
            .mount(&server)
            .await;

        let client = reqwest::Client::new();
        let resp = submit_torrent(&client, &server.uri(), b"data".to_vec(), "Anime")
            .await
            .expect("a 2xx must not error even when the body is not JSON");
        assert_eq!(resp.message.as_deref(), Some("<html>proxy</html>"));
        assert!(resp.info_hash.is_none());
    }

    #[tokio::test]
    async fn ensure_authenticated_fails_open_on_a_rejected_login() {
        // Documented contract: a wrong password only logs a warning. The
        // function returns unit either way, so a bad `api_password` is not
        // surfaced here — every later submit fails its own auth check instead.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/auth/status"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/login"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Invalid password"))
            .mount(&server)
            .await;

        let client = reqwest::Client::new();
        ensure_authenticated(&client, &server.uri(), "wrong").await;
    }

    #[tokio::test]
    async fn health_check_is_false_when_the_api_is_unhealthy() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/stats"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;

        let client = reqwest::Client::new();
        assert!(!health_check(&client, &server.uri()).await);
    }
}
