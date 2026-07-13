//! JWT cookie-based authentication middleware.
//!
//! When `RUSTORRENT_ADMIN_PASSWORD` is set, all routes (except the login
//! endpoints) require a valid JWT in a cookie.  The JWT is signed with
//! an HS256 key that is persisted to `<data_dir>/jwt_secret.key` so
//! that tokens survive server restarts.

use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use jsonwebtoken::{
    decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation,
};
use serde::{Deserialize, Serialize};

/// JWT claims embedded in every token.
#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    /// Subject (always "admin" for now).
    pub sub: String,
    /// Issued-at (Unix timestamp).
    pub iat: u64,
    /// Expiration (Unix timestamp).
    pub exp: u64,
}

/// How long a JWT is valid, in seconds.  Default: 30 days.
const TOKEN_LIFETIME_SECS: u64 = 60 * 60 * 24 * 30;

/// Cookie name for the JWT.
pub const SESSION_COOKIE: &str = "rustorrent_token";

/// Shared authentication state.
#[derive(Clone)]
pub struct AuthState {
    /// `None` means auth is disabled (no password configured).
    inner: Option<Arc<AuthInner>>,
}

struct AuthInner {
    /// The admin password (plaintext, from env var).
    password: String,
    /// HS256 signing key (persisted to disk).
    encoding_key: EncodingKey,
    /// HS256 validation key.
    decoding_key: DecodingKey,
}

impl AuthState {
    /// Create a new auth state.  Pass `None` to disable authentication.
    ///
    /// `secret_path` is the file where the HS256 key is stored/loaded.
    /// If the file doesn't exist, a new random 32-byte key is generated
    /// and persisted.
    pub fn new(password: Option<String>, secret_path: PathBuf) -> Self {
        let inner = password.map(|pw| {
            let secret = load_or_create_secret(&secret_path);
            Arc::new(AuthInner {
                password: pw,
                encoding_key: EncodingKey::from_secret(&secret),
                decoding_key: DecodingKey::from_secret(&secret),
            })
        });
        Self { inner }
    }

    /// Whether authentication is enabled.
    pub fn is_enabled(&self) -> bool {
        self.inner.is_some()
    }

    /// Validate a password and return a signed JWT on success.
    pub fn login(&self, password: &str) -> Option<String> {
        let inner = self.inner.as_ref()?;
        if constant_time_eq(password.as_bytes(), inner.password.as_bytes()) {
            Some(self.issue_token())
        } else {
            None
        }
    }

    /// Decode and validate a JWT, returning the claims on success.
    pub fn validate_token(&self, token: &str) -> Option<Claims> {
        let inner = self.inner.as_ref()?;
        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_required_spec_claims(&["exp", "sub", "iat"]);
        validation.sub = Some("admin".to_string());
        decode::<Claims>(token, &inner.decoding_key, &validation)
            .ok()
            .map(|td| td.claims)
    }

    /// Check if a token's age is past the refresh threshold (half its lifetime).
    pub fn needs_refresh(&self, claims: &Claims) -> bool {
        let age = now_unix().saturating_sub(claims.iat);
        age > TOKEN_LIFETIME_SECS / 2
    }

    /// Issue a new JWT with standard claims.
    pub fn issue_token(&self) -> String {
        let inner = self.inner.as_ref().expect("auth enabled");
        let now = now_unix();
        let claims = Claims {
            sub: "admin".to_string(),
            iat: now,
            exp: now + TOKEN_LIFETIME_SECS,
        };
        encode(&Header::default(), &claims, &inner.encoding_key)
            .expect("JWT encoding should never fail")
    }

    /// Build a Set-Cookie header value for a fresh JWT.
    pub fn refresh_cookie(&self) -> String {
        let token = self.issue_token();
        format!(
            "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
            SESSION_COOKIE,
            token,
            TOKEN_LIFETIME_SECS,
        )
    }
}

/// Load the HS256 secret from `path`, or generate + persist a new one.
fn load_or_create_secret(path: &PathBuf) -> Vec<u8> {
    if let Ok(data) = std::fs::read(path) {
        if data.len() >= 32 {
            tracing::debug!("Loaded JWT secret from {}", path.display());
            // Tighten permissions on an existing secret that a previous version
            // (or an attacker pre-creating the path) may have left world-readable.
            tighten_secret_perms(path);
            return data;
        }
        tracing::warn!(
            "JWT secret file {} is too short ({} bytes), regenerating",
            path.display(),
            data.len()
        );
    }

    // Generate a new 32-byte random secret.
    let mut secret = vec![0u8; 32];
    for b in &mut secret {
        *b = rand::random();
    }

    // Persist it with owner-only permissions — anyone who can read this file
    // can forge admin tokens, so it must never be world-readable.
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match write_secret_file(path, &secret) {
        Ok(()) => tracing::info!("Generated new JWT secret at {}", path.display()),
        Err(e) => tracing::warn!(
            "Failed to persist JWT secret to {} (tokens will not survive restart): {}",
            path.display(),
            e
        ),
    }

    secret
}

/// Write the secret file with mode 0600 on Unix (owner read/write only).
fn write_secret_file(path: &PathBuf, secret: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(secret)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, secret)
    }
}

/// Ensure an existing secret file is mode 0600 (owner-only). Best-effort:
/// logs a warning on failure but does not abort startup.
fn tighten_secret_perms(path: &PathBuf) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let mode = meta.permissions().mode() & 0o777;
            if mode != 0o600 {
                if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
                    tracing::warn!("Could not tighten permissions on JWT secret {}: {}", path.display(), e);
                } else {
                    tracing::info!("Tightened JWT secret {} to mode 0600", path.display());
                }
            }
        }
    }
    #[cfg(not(unix))]
    { let _ = path; }
}

/// Current Unix timestamp in seconds.
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock before UNIX epoch")
        .as_secs()
}

/// Constant-time byte comparison to avoid timing attacks on password checks.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Axum middleware that enforces authentication.
///
/// Unauthenticated requests to anything other than the login endpoints
/// receive a `401 Unauthorized`.  The login page itself (`/login`,
/// `/api/login`) is always accessible.
///
/// When a valid token is past half its lifetime, the response includes
/// a fresh `Set-Cookie` so active sessions never expire (sliding window).
pub async fn require_auth(
    State(auth): State<AuthState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    // If auth is disabled, pass through.
    if !auth.is_enabled() {
        return next.run(req).await;
    }

    let path = req.uri().path();

    // Always allow login endpoints.
    if path == "/login" || path == "/api/login" || path.starts_with("/assets/") {
        return next.run(req).await;
    }

    // Check for a valid JWT cookie.
    if let Some(cookie_header) = req.headers().get(header::COOKIE) {
        if let Ok(cookies) = cookie_header.to_str() {
            for part in cookies.split(';') {
                let part = part.trim();
                if let Some(value) = part.strip_prefix(&format!("{}=", SESSION_COOKIE)) {
                    if let Some(claims) = auth.validate_token(value) {
                        let needs_refresh = auth.needs_refresh(&claims);
                        let mut response = next.run(req).await;
                        if needs_refresh {
                            if let Ok(hv) = auth.refresh_cookie().parse() {
                                response.headers_mut().append(header::SET_COOKIE, hv);
                            }
                        }
                        return response;
                    }
                }
            }
        }
    }

    // Not authenticated.  API calls get 401 JSON; browser requests
    // get redirected to the login page.
    if path.starts_with("/api/") || path == "/ws" || path == "/events" {
        (StatusCode::UNAUTHORIZED, "Authentication required").into_response()
    } else {
        Response::builder()
            .status(StatusCode::SEE_OTHER)
            .header(header::LOCATION, "/login")
            .body(Body::empty())
            .unwrap()
    }
}
