//! Outbound email notifications over SMTP.
//!
//! Listens on the download event broadcast channel and sends an email
//! to the configured recipients when a download completes.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use lettre::message::{header::ContentType, Mailbox};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use tokio::sync::{broadcast, RwLock};

use crate::config::{AppConfig, SmtpConfig, SmtpSecurity};
use crate::download::{DownloadEvent, DownloadManager};
use crate::torrent::ManagedTorrent;

/// Build an SMTP transport from the configuration.
fn build_transport(cfg: &SmtpConfig) -> Result<AsyncSmtpTransport<Tokio1Executor>> {
    let host = cfg.host.trim();
    if host.is_empty() {
        anyhow::bail!("SMTP host is not set");
    }
    let mut builder = match cfg.security {
        SmtpSecurity::None => {
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
        }
        SmtpSecurity::StartTls => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host)
            .context("invalid SMTP host for STARTTLS")?,
        SmtpSecurity::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(host)
            .context("invalid SMTP host for TLS")?,
    };
    builder = builder
        .port(cfg.port)
        .timeout(Some(Duration::from_secs(cfg.timeout_secs.max(1))));
    if !cfg.username.trim().is_empty() {
        builder = builder.credentials(Credentials::new(
            cfg.username.trim().to_string(),
            cfg.password.clone(),
        ));
    }
    Ok(builder.build())
}

/// Build a message addressed per the configuration.
fn build_message(cfg: &SmtpConfig, subject: &str, body: String) -> Result<Message> {
    let from: Mailbox = cfg
        .from
        .trim()
        .parse()
        .with_context(|| format!("invalid From address: {:?}", cfg.from))?;
    let mut msg = Message::builder().from(from).subject(subject);
    let mut recipients = 0;
    for to in cfg.to.iter().map(|t| t.trim()).filter(|t| !t.is_empty()) {
        let mb: Mailbox = to
            .parse()
            .with_context(|| format!("invalid To address: {:?}", to))?;
        msg = msg.to(mb);
        recipients += 1;
    }
    if recipients == 0 {
        anyhow::bail!("no recipient addresses configured");
    }
    msg.header(ContentType::TEXT_PLAIN)
        .body(body)
        .context("failed to build email")
}

/// Send one email with the given subject and plain-text body.
pub async fn send_mail(cfg: &SmtpConfig, subject: &str, body: String) -> Result<()> {
    let transport = build_transport(cfg)?;
    let message = build_message(cfg, subject, body)?;
    transport
        .send(message)
        .await
        .context("SMTP delivery failed")?;
    Ok(())
}

/// Send a test message to verify the configuration end to end.
pub async fn send_test(cfg: &SmtpConfig) -> Result<()> {
    let body = format!(
        "This is a test message from rustorrent.\n\nSent at {}.\nIf you received this, SMTP notifications are working.\n",
        chrono::Local::now().to_rfc2822()
    );
    send_mail(cfg, "[rustorrent] Test email", body).await
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{} {}", bytes, UNITS[i])
    } else {
        format!("{:.2} {}", v, UNITS[i])
    }
}

fn format_duration(secs: i64) -> String {
    let secs = secs.max(0);
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if h > 0 {
        format!("{}h {}m {}s", h, m, s)
    } else if m > 0 {
        format!("{}m {}s", m, s)
    } else {
        format!("{}s", s)
    }
}

/// Subject and body for a download-completed notification.
pub fn completion_email(torrent: &ManagedTorrent) -> (String, String) {
    let subject = format!("[rustorrent] Download complete: {}", torrent.name);
    let elapsed = torrent
        .completed_at
        .map(|c| format_duration((c - torrent.added_at).num_seconds()))
        .unwrap_or_else(|| "unknown".to_string());
    let mut body = format!(
        "Download completed.\n\nName:       {}\nSize:       {}\nSave path:  {}\n",
        torrent.name,
        format_size(torrent.total_size()),
        torrent.save_path.display(),
    );
    if let Some(cat) = torrent.category.as_deref().filter(|c| !c.is_empty()) {
        body.push_str(&format!("Category:   {}\n", cat));
    }
    body.push_str(&format!(
        "Downloaded: {}\nUploaded:   {}\nElapsed:    {}\nInfo hash:  {}\n",
        format_size(torrent.downloaded),
        format_size(torrent.uploaded),
        elapsed,
        torrent.info_hash,
    ));
    (subject, body)
}

/// Spawn a background task that emails recipients on download completion.
///
/// Delivery failures are logged and never propagate.
pub fn spawn_email_listener(
    mut event_rx: broadcast::Receiver<DownloadEvent>,
    download_manager: Arc<DownloadManager>,
    config: Arc<RwLock<AppConfig>>,
) {
    tokio::spawn(async move {
        loop {
            let event = match event_rx.recv().await {
                Ok(ev) => ev,
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("email listener lagged by {} events", n);
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };

            let DownloadEvent::DownloadCompleted(info_hash) = event else {
                continue;
            };

            let smtp = {
                let cfg = config.read().await;
                if !cfg.smtp.enabled || !cfg.smtp.notify_on_complete || !cfg.smtp.is_configured() {
                    continue;
                }
                cfg.smtp.clone()
            };

            let Some(torrent) = download_manager.get_torrent(&info_hash).await else {
                tracing::warn!(info_hash = %info_hash, "email: torrent not found, skipping");
                continue;
            };

            let (subject, body) = completion_email(&torrent);
            tokio::spawn(async move {
                match send_mail(&smtp, &subject, body).await {
                    Ok(()) => tracing::info!(name = %torrent.name, "email: completion notification sent"),
                    Err(e) => tracing::error!(name = %torrent.name, "email: delivery failed: {:#}", e),
                }
            });
        }
        tracing::debug!("email listener shut down");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> SmtpConfig {
        SmtpConfig {
            host: "smtp.example.com".into(),
            from: "Rustorrent <rt@example.com>".into(),
            to: vec!["a@example.com".into(), " ".into(), "b@example.com".into()],
            ..Default::default()
        }
    }

    #[test]
    fn build_message_skips_blank_recipients() {
        let msg = build_message(&cfg(), "hi", "body".into()).unwrap();
        let envelope = msg.envelope();
        assert_eq!(envelope.to().len(), 2);
    }

    #[test]
    fn build_message_rejects_no_recipients() {
        let mut c = cfg();
        c.to = vec![];
        assert!(build_message(&c, "hi", "body".into()).is_err());
    }

    #[test]
    fn build_message_rejects_bad_from() {
        let mut c = cfg();
        c.from = "not an address".into();
        assert!(build_message(&c, "hi", "body".into()).is_err());
    }

    #[test]
    fn build_transport_rejects_empty_host() {
        let mut c = cfg();
        c.host = "  ".into();
        assert!(build_transport(&c).is_err());
    }

    // The pooled transport spawns a maintenance task on build, so it
    // must be constructed inside a Tokio runtime.
    #[tokio::test]
    async fn build_transport_all_security_modes() {
        for sec in [SmtpSecurity::None, SmtpSecurity::StartTls, SmtpSecurity::Tls] {
            let mut c = cfg();
            c.security = sec;
            assert!(build_transport(&c).is_ok(), "{:?}", sec);
        }
    }

    #[test]
    fn size_and_duration_formatting() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.50 KiB");
        assert_eq!(format_duration(3661), "1h 1m 1s");
        assert_eq!(format_duration(61), "1m 1s");
        assert_eq!(format_duration(-5), "0s");
    }
}
