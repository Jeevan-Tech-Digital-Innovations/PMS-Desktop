//! Axis identity: mobile login / refresh / logout, company switch, keychain (docs/ARCHITECTURE.md section 2).
//!
//! Axis JSON is snake_case. The access token lives only in memory; the refresh token and the device id
//! live in the OS keychain. The refresh token rotates, so only one refresh is ever in flight.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Deserializer};
use serde_json::json;

use crate::config::{self, KEYCHAIN_SERVICE};
use crate::error::{AppError, AppResult};

const REFRESH_KEY: &str = "refresh_token";
const DEVICE_KEY: &str = "device_id";
/// Refresh this long before the access token expires.
const REFRESH_MARGIN: Duration = Duration::from_secs(60);

// ── Secret storage ───────────────────────────────────────────────────────────

pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Option<String>;
    fn set(&self, key: &str, value: &str) -> bool;
    fn delete(&self, key: &str);
}

/// OS keychain: Windows Credential Manager, Linux Secret Service (GNOME Keyring / KWallet over D-Bus), macOS
/// Keychain. Service name = the app identifier, so staging and production builds keep separate sessions.
///
/// When the keychain refuses a write (for example no Secret Service on a Linux desktop), the value is kept in
/// memory for this run only: the employee signs in again next start. Secrets are never written to a file.
pub struct KeychainStore {
    service: &'static str,
    memory: MemoryStore,
    /// Last value seen in the keychain, used only when a read fails (a keyring that is locked or restarting
    /// after sleep must not look like "signed out").
    cache: MemoryStore,
    warned: AtomicBool,
}

impl KeychainStore {
    pub fn new() -> Self {
        Self::for_service(KEYCHAIN_SERVICE)
    }

    fn for_service(service: &'static str) -> Self {
        #[cfg(target_os = "macos")]
        crate::mac_keychain::disable_popups();
        Self {
            service,
            memory: MemoryStore::default(),
            cache: MemoryStore::default(),
            warned: AtomicBool::new(false),
        }
    }

    fn entry(&self, key: &str) -> keyring::Result<keyring::Entry> {
        #[cfg(target_os = "macos")]
        crate::mac_keychain::remove_if_from_another_build(self.service, key);
        keyring::Entry::new(self.service, key)
    }

    fn warn_once(&self, what: &str, key: &str, e: &keyring::Error) {
        if !self.warned.swap(true, Ordering::Relaxed) {
            log::warn!("keychain {what} failed for {key}: {e}; keeping the session in memory only (sign in again after restart)");
        }
    }
}

impl Default for KeychainStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretStore for KeychainStore {
    fn get(&self, key: &str) -> Option<String> {
        if let Some(v) = self.memory.get(key) {
            // An earlier write failed, so the keychain still holds the previous (rotated) value: try again.
            if self.entry(key).and_then(|e| e.set_password(&v)).is_ok() {
                self.memory.delete(key);
                self.cache.set(key, &v);
            }
            return Some(v);
        }
        match self.entry(key).and_then(|e| e.get_password()) {
            Ok(v) if !v.is_empty() => {
                self.cache.set(key, &v);
                Some(v)
            }
            Ok(_) | Err(keyring::Error::NoEntry) => {
                self.cache.delete(key);
                None
            }
            Err(e) => {
                self.warn_once("read", key, &e);
                self.cache.get(key)
            }
        }
    }
    /// `false` when the value is only held in memory (callers may keep a non-secret copy elsewhere).
    fn set(&self, key: &str, value: &str) -> bool {
        match self.entry(key).and_then(|e| e.set_password(value)) {
            Ok(()) => {
                self.memory.delete(key);
                self.cache.set(key, value);
                true
            }
            Err(e) => {
                self.warn_once("write", key, &e);
                self.memory.set(key, value);
                false
            }
        }
    }
    fn delete(&self, key: &str) {
        self.memory.delete(key);
        self.cache.delete(key);
        if let Ok(e) = self.entry(key) {
            let _ = e.delete_credential();
        }
    }
}

/// In-memory store (self-test and unit tests: never touches the real keychain).
#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<String, String>>);

impl SecretStore for MemoryStore {
    fn get(&self, key: &str) -> Option<String> {
        self.0.lock().ok()?.get(key).cloned()
    }
    fn set(&self, key: &str, value: &str) -> bool {
        if let Ok(mut m) = self.0.lock() {
            m.insert(key.into(), value.into());
        }
        true
    }
    fn delete(&self, key: &str) {
        if let Ok(mut m) = self.0.lock() {
            m.remove(key);
        }
    }
}

// ── Axis payloads ────────────────────────────────────────────────────────────

fn de_string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::String(s) => s,
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    })
}

fn de_opt_string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let s = de_string(d)?;
    Ok(if s.is_empty() { None } else { Some(s) })
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AxisUser {
    #[serde(default, deserialize_with = "de_string")]
    pub id: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub first_name: Option<String>,
    #[serde(default)]
    pub last_name: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
}

impl AxisUser {
    pub fn best_display_name(&self) -> String {
        if let Some(d) = self.display_name.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
            return d.to_string();
        }
        let full = format!(
            "{} {}",
            self.first_name.as_deref().unwrap_or("").trim(),
            self.last_name.as_deref().unwrap_or("").trim()
        );
        let full = full.trim();
        if full.is_empty() { self.email.clone() } else { full.to_string() }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Membership {
    #[serde(default, deserialize_with = "de_string")]
    pub tenant_id: String,
    #[serde(default)]
    pub tenant_name: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct AuthResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_string")]
    active_tenant_id: Option<String>,
    #[serde(default)]
    user: Option<AxisUser>,
    #[serde(default)]
    memberships: Option<Vec<Membership>>,
    /// App → role in the active company, e.g. `{"pms": "member"}`.
    #[serde(default)]
    roles: Option<serde_json::Value>,
}

fn pms_role(roles: Option<&serde_json::Value>) -> Option<String> {
    roles.map(|r| r.get("pms").and_then(|v| v.as_str()).unwrap_or("").to_string())
}

#[derive(Debug, Clone, Deserialize)]
struct SwitchResponse {
    access_token: String,
    #[serde(default, deserialize_with = "de_opt_string")]
    active_tenant_id: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    roles: Option<serde_json::Value>,
}

/// Whether a refresh response really says "this session is over". Only Axis may sign the employee out: after a
/// sleep or a network change the answer can come from a captive portal, proxy, firewall or Cloudflare instead,
/// and those must be retried.
fn is_session_rejected(status: u16, body: &str) -> bool {
    let lower = body.trim_start().to_ascii_lowercase();
    if lower.contains("cloudflare") || lower.contains("error code: 10") {
        return false;
    }
    match status {
        401 => !lower.starts_with('<'),
        400 | 403 => serde_json::from_str::<serde_json::Value>(body).is_ok_and(|v| v.is_object()),
        _ => false,
    }
}

// ── State ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct AuthState {
    access_token: String,
    expires_at: Instant,
    pub user: AxisUser,
    pub memberships: Vec<Membership>,
    pub active_tenant_id: String,
    /// PMS role in the active company; empty when Axis did not say.
    pub pms_role: String,
}

/// Public view of the signed-in identity (no tokens).
#[derive(Debug, Clone)]
pub struct Identity {
    pub user: AxisUser,
    pub memberships: Vec<Membership>,
    pub active_tenant_id: String,
    /// PMS role in the active company; empty when Axis did not say.
    pub pms_role: String,
}

pub struct Auth {
    http: reqwest::Client,
    axis_url: String,
    store: Arc<dyn SecretStore>,
    state: RwLock<Option<AuthState>>,
    generation: AtomicU64,
    refresh_lock: tokio::sync::Mutex<()>,
    /// Fired when Axis rejects the refresh token (forced sign-out).
    pub forced_out: tokio::sync::Notify,
}

fn expiry(expires_in: Option<i64>) -> Instant {
    let secs = expires_in.filter(|s| *s > 0).unwrap_or(900) as u64;
    Instant::now() + Duration::from_secs(secs)
}

impl Auth {
    pub fn new(http: reqwest::Client, axis_url: String, store: Arc<dyn SecretStore>) -> Self {
        Self {
            http,
            axis_url,
            store,
            state: RwLock::new(None),
            generation: AtomicU64::new(0),
            refresh_lock: tokio::sync::Mutex::new(()),
            forced_out: tokio::sync::Notify::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/auth/{}", self.axis_url, path)
    }

    pub fn device_id(&self) -> String {
        if let Some(id) = self.store.get(DEVICE_KEY) {
            return id;
        }
        // Fallback file keeps the id stable if the keychain is unavailable.
        let file = config::data_dir().join("device_id");
        let id = std::fs::read_to_string(&file)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        // The device id is not a secret; keep a file copy when the keychain only held it in memory, and always on
        // macOS, where an update of the app cannot read the old entry (mac_keychain.rs).
        if !self.store.set(DEVICE_KEY, &id) || cfg!(target_os = "macos") {
            let _ = std::fs::create_dir_all(config::data_dir());
            let _ = std::fs::write(&file, &id);
        }
        id
    }

    pub fn is_signed_in(&self) -> bool {
        self.state.read().map(|s| s.is_some()).unwrap_or(false)
    }

    pub fn has_stored_session(&self) -> bool {
        self.store.get(REFRESH_KEY).is_some()
    }

    pub fn identity(&self) -> Option<Identity> {
        let s = self.state.read().ok()?;
        s.as_ref().map(|s| Identity {
            user: s.user.clone(),
            memberships: s.memberships.clone(),
            active_tenant_id: s.active_tenant_id.clone(),
            pms_role: s.pms_role.clone(),
        })
    }

    fn apply(&self, r: AuthResponse) -> AppResult<()> {
        if let Some(rt) = r.refresh_token.as_deref().filter(|t| !t.is_empty()) {
            self.store.set(REFRESH_KEY, rt);
        }
        let mut guard = self.state.write().map_err(|_| AppError::server("auth state poisoned"))?;
        let prev = guard.take();
        let user = r.user.or_else(|| prev.as_ref().map(|p| p.user.clone())).unwrap_or_default();
        let memberships = r
            .memberships
            .filter(|m| !m.is_empty())
            .or_else(|| prev.as_ref().map(|p| p.memberships.clone()))
            .unwrap_or_default();
        let active = r
            .active_tenant_id
            .or_else(|| prev.as_ref().map(|p| p.active_tenant_id.clone()))
            .or_else(|| memberships.first().map(|m| m.tenant_id.clone()))
            .unwrap_or_default();
        let pms_role =
            pms_role(r.roles.as_ref()).or_else(|| prev.as_ref().map(|p| p.pms_role.clone())).unwrap_or_default();
        *guard = Some(AuthState {
            access_token: r.access_token,
            expires_at: expiry(r.expires_in),
            user,
            memberships,
            active_tenant_id: active,
            pms_role,
        });
        self.generation.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn post_json(&self, path: &str, body: serde_json::Value, bearer: Option<&str>) -> AppResult<(u16, String)> {
        let mut req = self.http.post(self.url(path)).json(&body);
        if let Some(t) = bearer {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        Ok((status, text))
    }

    pub async fn sign_in(&self, email: &str, password: &str) -> AppResult<()> {
        let email = email.trim();
        if email.is_empty() || password.is_empty() {
            return Err(AppError::validation("Enter your email and password."));
        }
        let body = json!({
            "email": email,
            "password": password,
            "device_id": self.device_id(),
            "device_name": config::device_name(),
            "platform": config::platform(),
        });
        let (status, text) = self.post_json("mobile/authenticate", body, None).await?;
        match status {
            200..=299 => {
                let r: AuthResponse = serde_json::from_str(&text)
                    .map_err(|_| AppError::server("Unexpected sign-in response from Axis."))?;
                self.apply(r)
            }
            401 => Err(AppError::unauthorized("Incorrect email or password.")),
            400 | 422 => Err(AppError::unauthorized(AppError::from_status(status, &text).message)),
            _ => Err(AppError::from_status(status, &text)),
        }
    }

    /// Restore a stored session at start-up. `Ok(false)` when nothing is stored.
    pub async fn restore(&self) -> AppResult<bool> {
        if !self.has_stored_session() {
            return Ok(false);
        }
        let generation = self.generation.load(Ordering::SeqCst);
        self.refresh(generation).await.map(|_| true)
    }

    /// Refresh the access token unless another caller already did since `seen_generation`.
    pub async fn refresh(&self, seen_generation: u64) -> AppResult<()> {
        let _guard = self.refresh_lock.lock().await;
        if self.generation.load(Ordering::SeqCst) != seen_generation && self.is_signed_in() {
            return Ok(());
        }
        let Some(rt) = self.store.get(REFRESH_KEY) else {
            self.clear_local();
            return Err(AppError::not_signed_in());
        };
        let body = json!({ "refresh_token": rt, "device_id": self.device_id() });
        let (status, text) = self.post_json("mobile/refresh", body, None).await?;
        match status {
            200..=299 => {
                let r: AuthResponse = serde_json::from_str(&text)
                    .map_err(|_| AppError::server("Unexpected refresh response from Axis."))?;
                self.apply(r)
            }
            _ if is_session_rejected(status, &text) => {
                log::warn!("Axis rejected the refresh token ({status}); signing out");
                let was_signed_in = self.is_signed_in();
                self.store.delete(REFRESH_KEY);
                self.clear_local();
                if was_signed_in {
                    self.forced_out.notify_one();
                }
                Err(AppError::unauthorized("Your session has ended. Please sign in again."))
            }
            // Anything else is temporary (retryable): the stored session is kept.
            _ => Err(AppError::server(format!("Couldn't renew your session ({status}). We'll retry automatically."))),
        }
    }

    /// The access token as it is, without refreshing or waiting (shutdown path). `None` when signed out.
    pub fn cached_access_token(&self) -> Option<String> {
        self.state.read().ok()?.as_ref().map(|s| s.access_token.clone())
    }

    /// Current access token (refreshing 60 s before expiry) and its generation.
    pub async fn access_token(&self) -> AppResult<(String, u64)> {
        let (token, expires_at, generation) = {
            let s = self.state.read().map_err(|_| AppError::server("auth state poisoned"))?;
            let s = s.as_ref().ok_or_else(AppError::not_signed_in)?;
            (s.access_token.clone(), s.expires_at, self.generation.load(Ordering::SeqCst))
        };
        if expires_at.saturating_duration_since(Instant::now()) > REFRESH_MARGIN {
            return Ok((token, generation));
        }
        match self.refresh(generation).await {
            Ok(()) => {}
            // Offline: still try the old token; the API answers 401 if it's really dead.
            Err(e) if e.is_retryable() => return Ok((token, generation)),
            Err(e) => return Err(e),
        }
        let s = self.state.read().map_err(|_| AppError::server("auth state poisoned"))?;
        let s = s.as_ref().ok_or_else(AppError::not_signed_in)?;
        Ok((s.access_token.clone(), self.generation.load(Ordering::SeqCst)))
    }

    pub async fn switch_tenant(&self, tenant_id: &str) -> AppResult<()> {
        let (token, _) = self.access_token().await?;
        let (status, text) = self.post_json("switch-tenant", json!({ "tenant_id": tenant_id }), Some(&token)).await?;
        if !(200..300).contains(&status) {
            return Err(AppError::from_status(status, &text));
        }
        let r: SwitchResponse =
            serde_json::from_str(&text).map_err(|_| AppError::server("Unexpected switch-company response from Axis."))?;
        let mut guard = self.state.write().map_err(|_| AppError::server("auth state poisoned"))?;
        if let Some(s) = guard.as_mut() {
            s.access_token = r.access_token;
            s.expires_at = expiry(r.expires_in);
            s.active_tenant_id = r.active_tenant_id.unwrap_or_else(|| tenant_id.to_string());
            // Another company, another role: never carry the old one over.
            s.pms_role = pms_role(r.roles.as_ref()).unwrap_or_default();
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Revoke the refresh token at Axis (best effort) and forget everything locally.
    pub async fn sign_out(&self) {
        // Wait for a refresh in flight, or it would store a new token after we deleted this one.
        let _guard = self.refresh_lock.lock().await;
        if let Some(rt) = self.store.get(REFRESH_KEY) {
            let res = self.post_json("mobile/logout", json!({ "refresh_token": rt }), None).await;
            if let Err(e) = res {
                log::info!("Axis logout failed (ignored): {e}");
            }
        }
        self.store.delete(REFRESH_KEY);
        self.clear_local();
    }

    /// Unit tests: signed in as user `u1` with a PMS role, without a server.
    #[cfg(test)]
    pub(crate) fn sign_in_for_test(&self, role: &str) {
        let r = json!({"access_token": "t", "refresh_token": "r", "expires_in": 900, "user": {"id": "u1"}, "roles": {"pms": role}});
        self.apply(serde_json::from_value(r).unwrap()).unwrap();
    }

    fn clear_local(&self) {
        if let Ok(mut g) = self.state.write() {
            *g = None;
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_axis_authenticate_response() {
        let body = r#"{"access_token":"a","refresh_token":"r","expires_in":900,"active_tenant_id":"t1",
            "user":{"id":"u1","email":"e@x.com","first_name":"Anita","last_name":"Rao","display_name":null,"avatar_url":null},
            "memberships":[{"tenant_id":"t1","tenant_name":"Acme","slug":"acme","status":"active","apps_enabled":["pms"]}],
            "roles":{"pms":"member"},"permissions":[],"active_orgs":[]}"#;
        let r: AuthResponse = serde_json::from_str(body).unwrap();
        assert_eq!(r.memberships.as_ref().unwrap()[0].tenant_name.as_deref(), Some("Acme"));
        assert_eq!(r.user.as_ref().unwrap().best_display_name(), "Anita Rao");
        let auth = Auth::new(reqwest::Client::new(), "http://x".into(), Arc::new(MemoryStore::default()));
        auth.apply(r).unwrap();
        assert!(auth.is_signed_in());
        assert!(auth.has_stored_session());
        assert_eq!(auth.identity().unwrap().active_tenant_id, "t1");
        assert_eq!(auth.identity().unwrap().pms_role, "member");
    }

    #[test]
    fn only_axis_can_end_the_session() {
        assert!(is_session_rejected(401, r#"{"message":"Refresh token revoked"}"#));
        assert!(is_session_rejected(401, ""));
        assert!(is_session_rejected(400, r#"{"error":"invalid_grant"}"#));
        assert!(is_session_rejected(403, r#"{"message":"User disabled"}"#));
        // Captive portal, proxy, firewall, Cloudflare, server trouble.
        assert!(!is_session_rejected(403, "<html><body>Sign in to Wi-Fi</body></html>"));
        assert!(!is_session_rejected(401, "<!DOCTYPE html><title>Proxy login</title>"));
        assert!(!is_session_rejected(403, "error code: 1010"));
        assert!(!is_session_rejected(403, r#"{"title":"Error 1020","type":"https://developers.cloudflare.com/x"}"#));
        assert!(!is_session_rejected(400, "Bad Request"));
        assert!(!is_session_rejected(429, r#"{"message":"slow down"}"#));
        assert!(!is_session_rejected(503, ""));
    }

    /// One-shot stub of Axis: answers the next request with `status` and `body`.
    fn serve_once(status: u16, content_type: &'static str, body: &'static str) -> String {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut c, _)) = l.accept() {
                let mut buf = [0u8; 8192];
                let _ = c.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = c.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    /// An address where nothing listens (the connection is refused): an offline PC.
    fn closed_port() -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        format!("http://{addr}")
    }

    fn signed_in(base: String) -> Auth {
        let auth = Auth::new(reqwest::Client::new(), base, Arc::new(MemoryStore::default()));
        auth.apply(AuthResponse {
            access_token: "a1".into(),
            refresh_token: Some("r1".into()),
            expires_in: Some(900),
            active_tenant_id: None,
            user: None,
            memberships: None,
            roles: None,
        })
        .unwrap();
        auth
    }

    async fn refresh_now(auth: &Auth) -> AppResult<()> {
        let generation = auth.generation.load(Ordering::SeqCst);
        auth.refresh(generation).await
    }

    #[tokio::test]
    async fn captive_portal_answer_keeps_the_session() {
        let auth = signed_in(serve_once(403, "text/html", "<html><body>Sign in to Wi-Fi</body></html>"));
        let err = refresh_now(&auth).await.unwrap_err();
        assert!(err.is_retryable(), "{err}");
        assert!(auth.is_signed_in());
        assert!(auth.has_stored_session());
    }

    #[tokio::test]
    async fn cloudflare_block_keeps_the_session() {
        let auth = signed_in(serve_once(403, "text/plain", "error code: 1010"));
        assert!(refresh_now(&auth).await.is_err());
        assert!(auth.is_signed_in());
        assert!(auth.has_stored_session());
    }

    #[tokio::test]
    async fn axis_outage_keeps_the_session() {
        let auth = signed_in(serve_once(503, "text/plain", "Service Unavailable"));
        let err = refresh_now(&auth).await.unwrap_err();
        assert!(err.is_retryable());
        assert!(auth.is_signed_in());
        assert!(auth.has_stored_session());
    }

    #[tokio::test]
    async fn no_network_keeps_the_session() {
        let auth = signed_in(closed_port());
        let err = refresh_now(&auth).await.unwrap_err();
        assert_eq!(err.code, crate::error::ErrorCode::Offline);
        assert!(auth.is_signed_in());
        assert!(auth.has_stored_session());
    }

    #[tokio::test]
    async fn axis_rejecting_the_token_signs_out() {
        let auth = signed_in(serve_once(401, "application/json", r#"{"message":"Refresh token revoked"}"#));
        let err = refresh_now(&auth).await.unwrap_err();
        assert_eq!(err.code, crate::error::ErrorCode::Unauthorized);
        assert!(!auth.is_signed_in());
        assert!(!auth.has_stored_session());
    }

    #[tokio::test]
    async fn restore_without_network_is_retryable_not_a_sign_out() {
        let auth = signed_in(closed_port());
        let err = auth.restore().await.unwrap_err();
        assert!(err.is_retryable());
        assert!(auth.has_stored_session(), "the stored session must survive a failed restore");
    }

    #[test]
    fn numeric_ids_become_strings() {
        let m: Membership = serde_json::from_str(r#"{"tenant_id": 42}"#).unwrap();
        assert_eq!(m.tenant_id, "42");
    }
}

/// Real keychain, run by scripts/test-mac-keychain.sh from copies of this test program that macOS sees as different
/// builds of the app. The names say which build runs the step.
#[cfg(all(test, target_os = "macos"))]
mod mac_keychain_tests {
    use super::*;

    fn store() -> KeychainStore {
        KeychainStore::for_service("com.jeevantech.pms.desktop.test")
    }

    #[test]
    #[ignore]
    fn old_build_saves() {
        let s = store();
        assert!(s.set(REFRESH_KEY, "old"));
        assert!(s.set(REFRESH_KEY, "old rotated"));
    }

    #[test]
    #[ignore]
    fn old_build_reads_after_restart() {
        assert_eq!(store().get(REFRESH_KEY).as_deref(), Some("old rotated"));
    }

    #[test]
    #[ignore]
    fn new_build_starts_signed_out_and_saves() {
        let s = store();
        assert_eq!(s.get(REFRESH_KEY), None, "the entry of the old build must not be readable");
        assert!(s.set(REFRESH_KEY, "new"));
        assert_eq!(s.get(REFRESH_KEY).as_deref(), Some("new"));
    }

    #[test]
    #[ignore]
    fn new_build_reads_after_restart() {
        assert_eq!(store().get(REFRESH_KEY).as_deref(), Some("new"));
    }

    #[test]
    #[ignore]
    fn old_build_replaces_without_reading_first() {
        let s = store();
        assert!(s.set(REFRESH_KEY, "back"));
        assert_eq!(s.get(REFRESH_KEY).as_deref(), Some("back"));
    }

    #[test]
    #[ignore]
    fn old_build_signs_out() {
        let s = store();
        s.delete(REFRESH_KEY);
        assert_eq!(s.get(REFRESH_KEY), None);
    }
}
