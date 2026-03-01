//! HTTP delivery for webhook payloads with exponential-backoff retry.

use reqwest::Client;
use std::time::Duration;
use tokio::time::sleep;

/// Deliver a JSON payload to `url` via HTTP POST.
///
/// Retries with exponential backoff on transient failures (5xx responses
/// and connection/timeout errors).  Client errors (4xx) are never
/// retried because they indicate a problem with the URL or payload, not
/// a transient condition on the remote server.
///
/// `max_retries` is the total number of POST attempts (including the
/// first one).  After all attempts are exhausted the function logs an
/// error and returns — it never panics or propagates errors because a
/// failed webhook must not take down the main application loop.
///
/// `timeout` is applied per individual HTTP request, not across all
/// retries.  Pass `Duration::ZERO` to use the client's default.
pub async fn deliver(
    client: &Client,
    url: &str,
    payload: &str,
    max_retries: u32,
    timeout: Duration,
) {
    for attempt in 0..max_retries {
        let mut req = client
            .post(url)
            .header("Content-Type", "application/json")
            .body(payload.to_owned());

        if !timeout.is_zero() {
            req = req.timeout(timeout);
        }

        let result = req.send().await;

        match result {
            Ok(resp) => {
                let status = resp.status();

                if status.is_success() {
                    tracing::debug!(url, %status, "webhook delivered");
                    return;
                }

                if status.is_client_error() {
                    tracing::warn!(
                        url,
                        %status,
                        "webhook endpoint returned client error, not retrying",
                    );
                    return;
                }

                // 5xx — fall through to the retry path below.
                tracing::warn!(
                    url,
                    %status,
                    attempt = attempt + 1,
                    max_retries,
                    "webhook endpoint returned server error, retrying",
                );
            }
            Err(err) => {
                tracing::warn!(
                    url,
                    %err,
                    attempt = attempt + 1,
                    max_retries,
                    "webhook delivery failed (connection/timeout), retrying",
                );
            }
        }

        // Don't sleep after the final failed attempt — we're about to
        // log the error and bail out.
        if attempt + 1 < max_retries {
            let backoff_secs = 1u64 << (attempt + 1).min(4);
            sleep(Duration::from_secs(backoff_secs)).await;
        }
    }

    tracing::error!(
        url,
        max_retries,
        "webhook delivery failed after all retry attempts",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Read one full HTTP request from the stream (up to 4 KiB is more
    /// than enough for the tiny payloads in these tests).
    async fn read_request(stream: &mut tokio::net::TcpStream) -> String {
        let mut buf = vec![0u8; 4096];
        let n = stream.read(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf[..n]).to_string()
    }

    /// Write a minimal HTTP response with the given status code.
    async fn write_response(stream: &mut tokio::net::TcpStream, status: u16, reason: &str) {
        let resp = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        stream.write_all(resp.as_bytes()).await.unwrap();
    }

    // ── test: successful delivery on the first attempt ────────────

    #[tokio::test]
    async fn test_deliver_success() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/hook");

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let req = read_request(&mut stream).await;

            // Verify it's a POST with the right content-type and body.
            assert!(req.starts_with("POST "), "expected POST, got: {req}");
            let lower = req.to_lowercase();
            assert!(
                lower.contains("content-type: application/json"),
                "missing content-type header in: {req}",
            );
            assert!(
                req.contains(r#"{"event":"test"}"#),
                "payload not found in: {req}",
            );

            write_response(&mut stream, 200, "OK").await;
        });

        let client = Client::new();
        deliver(&client, &url, r#"{"event":"test"}"#, 3, Duration::from_secs(5)).await;

        server.await.unwrap();
    }

    // ── test: retries on 500, succeeds on second attempt ─────────

    #[tokio::test]
    async fn test_deliver_retries_on_server_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/hook");

        let server = tokio::spawn(async move {
            // First request: 500
            let (mut s1, _) = listener.accept().await.unwrap();
            read_request(&mut s1).await;
            write_response(&mut s1, 500, "Internal Server Error").await;

            // Second request: 200
            let (mut s2, _) = listener.accept().await.unwrap();
            read_request(&mut s2).await;
            write_response(&mut s2, 200, "OK").await;
        });

        let client = Client::new();
        // Use max_retries=2 so the backoff between attempt 0 and 1 is
        // 1<<1 = 2 seconds — short enough for a test.
        deliver(&client, &url, r#"{"ok":true}"#, 2, Duration::from_secs(5)).await;

        server.await.unwrap();
    }

    // ── test: no retry on 4xx ────────────────────────────────────

    #[tokio::test]
    async fn test_deliver_no_retry_on_client_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/hook");

        let server = tokio::spawn(async move {
            // Respond with 404 on the first (and only) connection.
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request(&mut stream).await;
            write_response(&mut stream, 404, "Not Found").await;

            // If deliver incorrectly retries we'll get a second
            // connection.  Wait briefly; if nothing arrives the test
            // passes.
            let second = tokio::time::timeout(Duration::from_millis(500), listener.accept()).await;

            assert!(
                second.is_err(),
                "deliver retried after a 4xx — should have stopped",
            );
        });

        let client = Client::new();
        deliver(&client, &url, r#"{"x":1}"#, 5, Duration::from_secs(5)).await;

        server.await.unwrap();
    }
}
