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
                encoding_key: EncodingKey::from_secret(&secret)
                    .expect("the JWT secret holds at least 32 bytes"),
                decoding_key: DecodingKey::from_secret(&secret)
                    .expect("the JWT secret holds at least 32 bytes"),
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
///
/// An existing file is only trusted when it is a *regular* file (never a
/// symlink), owned by the current effective uid, and at least 32 bytes long.
/// Anything else is refused and regenerated — a secret an attacker can read
/// or replace lets them forge admin tokens.
fn load_or_create_secret(path: &PathBuf) -> Vec<u8> {
    match read_existing_secret(path) {
        Ok(Some(secret)) => return secret,
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(
                "Refusing existing JWT secret at {} ({}) — regenerating",
                path.display(),
                e
            );
            // The path is untrustworthy: unlink it so the `create_new` below
            // cannot be defeated by a pre-created file or symlink.
            if let Err(e) = std::fs::remove_file(path) {
                tracing::warn!(
                    "Could not remove untrusted JWT secret {}: {}",
                    path.display(),
                    e
                );
            }
        }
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
        Ok(()) => {
            // `create_new` + `.mode(0600)` already lands the right bits, but a
            // restrictive umask/ACL or a non-Unix filesystem can still leave it
            // wrong — verify and tighten after writing.
            tighten_secret_perms(path);
            tracing::info!("Generated new JWT secret at {}", path.display());
        }
        Err(e) => tracing::warn!(
            "Failed to persist JWT secret to {} (tokens will not survive restart): {}",
            path.display(),
            e
        ),
    }

    secret
}

/// Read and validate a pre-existing secret file.
///
/// - `Ok(None)`   — no file exists; the caller should generate one.
/// - `Ok(Some(_))` — the file is trustworthy and its contents are returned.
/// - `Err(_)`     — the file exists but is unusable (symlink, not a regular
///   file, wrong owner, too short); the caller must regenerate.
fn read_existing_secret(path: &PathBuf) -> Result<Option<Vec<u8>>, String> {
    // `symlink_metadata` does NOT follow symlinks, so a planted link is
    // detected instead of silently traversed.
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot stat: {}", e)),
    };

    if meta.file_type().is_symlink() {
        return Err("path is a symlink".to_string());
    }
    if !meta.is_file() {
        return Err("path is not a regular file".to_string());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: `geteuid` is always safe — it takes no arguments and cannot fail.
        let euid = unsafe { libc::geteuid() };
        if meta.uid() != euid {
            return Err(format!(
                "owned by uid {} but we run as uid {}",
                meta.uid(),
                euid
            ));
        }
        if meta.nlink() > 1 {
            return Err(format!("has {} hard links", meta.nlink()));
        }
    }

    // Permissions may be too loose (an older version wrote 0644, or the umask
    // was permissive) — that is recoverable, so tighten rather than refuse.
    tighten_secret_perms(path);

    let data = std::fs::read(path).map_err(|e| format!("cannot read: {}", e))?;
    if data.len() < 32 {
        return Err(format!("too short ({} bytes)", data.len()));
    }

    tracing::debug!("Loaded JWT secret from {}", path.display());
    Ok(Some(data))
}

/// Write the secret file with mode 0600 on Unix (owner read/write only).
///
/// Uses `create_new` + `O_NOFOLLOW` so an attacker cannot win the race by
/// pre-creating the path (or a symlink to somewhere else) and thereby learn
/// or control the signing key.
fn write_secret_file(path: &PathBuf, secret: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        file.write_all(secret)?;
        file.sync_all()
    }
    #[cfg(not(unix))]
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.write_all(secret)?;
        file.sync_all()
    }
}

/// Ensure an existing secret file is mode 0600 (owner-only). Best-effort:
/// logs a warning on failure but does not abort startup.
fn tighten_secret_perms(path: &PathBuf) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if !meta.is_file() {
                return;
            }
            let mode = meta.permissions().mode() & 0o777;
            if mode != 0o600 {
                if let Err(e) =
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                {
                    tracing::warn!(
                        "Could not tighten permissions on JWT secret {}: {}",
                        path.display(),
                        e
                    );
                } else {
                    tracing::info!("Tightened JWT secret {} to mode 0600", path.display());
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_and_reloads_a_stable_secret() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jwt_secret.key");

        let first = load_or_create_secret(&path);
        assert_eq!(first.len(), 32);
        // A second load must reuse the persisted key so tokens survive restarts.
        assert_eq!(first, load_or_create_secret(&path));
    }

    #[cfg(unix)]
    #[test]
    fn new_secret_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jwt_secret.key");
        load_or_create_secret(&path);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn loose_permissions_are_tightened_on_load() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jwt_secret.key");
        std::fs::write(&path, vec![7u8; 32]).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let secret = load_or_create_secret(&path);
        assert_eq!(secret, vec![7u8; 32]);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_secret_is_refused_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("planted.key");
        std::fs::write(&target, vec![9u8; 64]).unwrap();
        let path = dir.path().join("jwt_secret.key");
        std::os::unix::fs::symlink(&target, &path).unwrap();

        let secret = load_or_create_secret(&path);
        // The attacker-controlled bytes must NOT become the signing key, and
        // the symlink must be gone (replaced by a real file we own).
        assert_ne!(secret, vec![9u8; 64]);
        assert_eq!(secret.len(), 32);
        assert!(!std::fs::symlink_metadata(&path).unwrap().file_type().is_symlink());
        // The link target is left untouched.
        assert_eq!(std::fs::read(&target).unwrap(), vec![9u8; 64]);
    }

    #[test]
    fn short_secret_is_regenerated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jwt_secret.key");
        std::fs::write(&path, b"tooshort").unwrap();

        let secret = load_or_create_secret(&path);
        assert_eq!(secret.len(), 32);
        assert_eq!(std::fs::read(&path).unwrap(), secret);
    }

    #[test]
    fn login_round_trips_a_token() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthState::new(Some("hunter2".to_string()), dir.path().join("jwt.key"));
        assert!(auth.is_enabled());
        assert!(auth.login("wrong").is_none());
        let token = auth.login("hunter2").expect("correct password");
        let claims = auth.validate_token(&token).expect("valid token");
        assert_eq!(claims.sub, "admin");
        assert!(!auth.needs_refresh(&claims));
    }

    // ── Negative-path coverage ────────────────────────────────────

    #[test]
    fn validate_token_rejects_foreign_tampered_and_malformed_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let a = AuthState::new(Some("hunter2".to_string()), dir.path().join("a.key"));
        let b = AuthState::new(Some("hunter2".to_string()), dir.path().join("b.key"));

        let token_b = b.login("hunter2").expect("b issues a token");
        assert!(
            a.validate_token(&token_b).is_none(),
            "a token signed with a different secret must not validate"
        );

        // Flip the last character of our own token's signature.
        let mine = a.login("hunter2").unwrap();
        let mut tampered = mine.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == 'A' { 'B' } else { 'A' });
        assert_ne!(tampered, mine);
        assert!(a.validate_token(&tampered).is_none());

        assert!(a.validate_token("not.a.jwt").is_none());
        assert!(a.validate_token("").is_none());
    }

    #[test]
    fn disabled_auth_issues_nothing_and_writes_no_secret() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jwt_secret.key");
        let auth = AuthState::new(None, path.clone());

        assert!(!auth.is_enabled());
        assert!(auth.login("").is_none());
        assert!(auth.login("hunter2").is_none());
        assert!(auth.validate_token("anything").is_none());
        assert!(
            !path.exists(),
            "no signing key should be generated when auth is disabled"
        );
    }

    #[cfg(unix)]
    #[test]
    fn hard_linked_secret_is_refused_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("planted.key");
        std::fs::write(&target, vec![3u8; 64]).unwrap();
        let path = dir.path().join("jwt_secret.key");
        std::fs::hard_link(&target, &path).unwrap();

        let secret = load_or_create_secret(&path);
        // The attacker-readable bytes must never become the signing key.
        assert_ne!(secret, vec![3u8; 64]);
        assert_eq!(secret.len(), 32);
        // The new file stands alone, and the link target is untouched.
        let meta = std::fs::symlink_metadata(&path).unwrap();
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(meta.nlink(), 1);
        }
        assert_eq!(std::fs::read(&path).unwrap(), secret);
        assert_eq!(std::fs::read(&target).unwrap(), vec![3u8; 64]);
    }

    // ── `require_auth` middleware harness ─────────────────────────

    /// Build a router wrapped in the real `require_auth` middleware with a
    /// handful of trivial routes covering the paths the middleware special-cases.
    fn auth_router(auth: AuthState) -> axum::Router {
        use axum::routing::get;
        axum::Router::new()
            .route("/api/ping", get(|| async { "pong" }))
            .route("/", get(|| async { "index" }))
            .route("/assets/x", get(|| async { "asset" }))
            .route("/login", get(|| async { "login" }))
            .layer(axum::middleware::from_fn_with_state(
                auth.clone(),
                require_auth,
            ))
            .with_state(())
    }

    async fn get_with_cookie(
        auth: &AuthState,
        path: &str,
        cookie: Option<&str>,
    ) -> Response {
        use tower::ServiceExt;
        let mut builder = Request::builder().uri(path).method("GET");
        if let Some(c) = cookie {
            builder = builder.header(header::COOKIE, c);
        }
        auth_router(auth.clone())
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    fn session_cookie(token: &str) -> String {
        format!("{}={}", SESSION_COOKIE, token)
    }

    #[tokio::test]
    async fn require_auth_rejects_api_calls_without_a_cookie() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthState::new(Some("hunter2".to_string()), dir.path().join("jwt.key"));
        let resp = get_with_cookie(&auth, "/api/ping", None).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn require_auth_redirects_browser_requests_to_login() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthState::new(Some("hunter2".to_string()), dir.path().join("jwt.key"));
        let resp = get_with_cookie(&auth, "/", None).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(resp.headers().get(header::LOCATION).unwrap(), "/login");
    }

    #[tokio::test]
    async fn require_auth_admits_a_valid_token() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthState::new(Some("hunter2".to_string()), dir.path().join("jwt.key"));
        let token = auth.login("hunter2").unwrap();
        let resp = get_with_cookie(&auth, "/api/ping", Some(&session_cookie(&token))).await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn require_auth_rejects_foreign_and_garbage_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthState::new(Some("hunter2".to_string()), dir.path().join("jwt.key"));
        let other = AuthState::new(Some("hunter2".to_string()), dir.path().join("other.key"));
        let foreign = other.login("hunter2").unwrap();

        for cookie in [session_cookie(&foreign), session_cookie("not.a.jwt")] {
            let resp = get_with_cookie(&auth, "/api/ping", Some(&cookie)).await;
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "cookie {} was accepted",
                cookie
            );
        }
    }

    #[tokio::test]
    async fn require_auth_always_allows_login_and_assets() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthState::new(Some("hunter2".to_string()), dir.path().join("jwt.key"));
        for path in ["/login", "/assets/x"] {
            let resp = get_with_cookie(&auth, path, None).await;
            assert_eq!(resp.status(), StatusCode::OK, "{} was gated", path);
        }
    }

    #[tokio::test]
    async fn require_auth_is_a_passthrough_when_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthState::new(None, dir.path().join("jwt.key"));
        let resp = get_with_cookie(&auth, "/api/ping", None).await;
        assert_eq!(resp.status(), StatusCode::OK);
    }
}
