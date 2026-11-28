//! Login for the send features. Viewing needs no login.
//!
//! - One shared password. Until it is changed, the default is DEFAULT_PASSWORD and a session
//!   created with it may do nothing except change the password.
//! - The password is stored only as a scrypt hash (meta key `auth_hash`), in the same format as
//!   the Python version: `scrypt$N$r$p$salthex$hashhex`.
//! - Sessions: random token in an HttpOnly, SameSite=Strict cookie; only a SHA-256 of the token
//!   is stored (table `sessions`).
//! - Failed logins are rate limited per client address.

use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::Result;
use base64::Engine;
use rand::RngCore;
use rusqlite::params;
use sha2::{Digest, Sha256};

use crate::db::{self, RowExt};
use crate::store::{now, Store};

pub const DEFAULT_PASSWORD: &str = "meshcore-mapper";
pub const MIN_PASSWORD_LEN: usize = 10;
pub const SESSION_DAYS: i64 = 30;
pub const COOKIE: &str = "mm_session";

const N: u64 = 1 << 14;
const R: u32 = 8;
const P: u32 = 1;

pub const MAX_FAILURES: usize = 5;
pub const FAILURE_WINDOW: f64 = 300.0;
pub const LOCKOUT: f64 = 300.0;

/// An error with an HTTP status (Python's AuthError / SendError).
#[derive(Debug, Clone, PartialEq)]
pub struct ApiError {
    pub message: String,
    pub status: u16,
}

impl ApiError {
    pub fn new(message: impl Into<String>, status: u16) -> Self {
        ApiError { message: message.into(), status }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for ApiError {}

fn scrypt_raw(password: &[u8], salt: &[u8], n: u64, r: u32, p: u32) -> Option<Vec<u8>> {
    if n < 2 || !n.is_power_of_two() {
        return None;
    }
    // Same limit as Python's hashlib.scrypt default (OpenSSL maxmem 32 MiB).
    if 128u128 * r as u128 * (n as u128 + 2) + 128u128 * r as u128 * p as u128 > 32 * 1024 * 1024 {
        return None;
    }
    let params = scrypt::Params::new(n.trailing_zeros() as u8, r, p, 32).ok()?;
    let mut out = vec![0u8; 32];
    scrypt::scrypt(password, salt, &params, &mut out).ok()?;
    Some(out)
}

pub fn hash_password(password: &str) -> String {
    let mut salt = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let h = scrypt_raw(password.as_bytes(), &salt, N, R, P).expect("scrypt");
    format!("scrypt${}${}${}${}${}", N, R, P, hex::encode(salt), hex::encode(h))
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn check_password(password: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 6 || parts[0] != "scrypt" {
        return false;
    }
    let (Ok(n), Ok(r), Ok(p)) = (parts[1].trim().parse::<u64>(), parts[2].trim().parse::<u32>(), parts[3].trim().parse::<u32>())
    else {
        return false;
    };
    let Ok(salt) = hex::decode(parts[4]) else { return false };
    let Some(got) = scrypt_raw(password.as_bytes(), &salt, n, r, p) else { return false };
    ct_eq(hex::encode(got).as_bytes(), parts[5].as_bytes())
}

pub fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn password_is_default(store: &Store) -> Result<bool> {
    Ok(store.get_meta("auth_hash")?.is_none())
}

type Failures = HashMap<String, Vec<f64>>;
type LockedUntil = HashMap<String, f64>;

/// Failed-login throttling (per process).
#[derive(Default)]
pub struct LoginThrottle {
    inner: Mutex<(Failures, LockedUntil)>,
}

impl LoginThrottle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check(&self, client: &str, at: Option<f64>) -> Result<(), ApiError> {
        let t = at.filter(|x| *x != 0.0).unwrap_or_else(now);
        let g = self.inner.lock().unwrap();
        let until = g.1.get(client).copied().unwrap_or(0.0);
        if until > t {
            return Err(ApiError::new(
                format!("Too many failed logins. Try again in {} s.", (until - t) as i64 + 1),
                429,
            ));
        }
        Ok(())
    }

    pub fn failed(&self, client: &str, at: Option<f64>) {
        let t = at.filter(|x| *x != 0.0).unwrap_or_else(now);
        let mut g = self.inner.lock().unwrap();
        let mut recent: Vec<f64> =
            g.0.get(client).map(|v| v.iter().copied().filter(|x| t - x < FAILURE_WINDOW).collect()).unwrap_or_default();
        recent.push(t);
        if recent.len() >= MAX_FAILURES {
            g.1.insert(client.to_string(), t + LOCKOUT);
            recent.clear();
        }
        g.0.insert(client.to_string(), recent);
    }

    pub fn succeeded(&self, client: &str) {
        self.inner.lock().unwrap().0.remove(client);
    }
}

/// `secrets.token_urlsafe(32)`.
pub fn new_token() -> String {
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

#[derive(Debug)]
pub enum AuthFail {
    Api(ApiError),
    Other(anyhow::Error),
}

impl From<ApiError> for AuthFail {
    fn from(e: ApiError) -> Self {
        AuthFail::Api(e)
    }
}
impl From<anyhow::Error> for AuthFail {
    fn from(e: anyhow::Error) -> Self {
        AuthFail::Other(e)
    }
}
impl From<rusqlite::Error> for AuthFail {
    fn from(e: rusqlite::Error) -> Self {
        AuthFail::Other(e.into())
    }
}

/// Returns (session token, must_change).
pub fn login(store: &Store, password: &str, client: &str, throttle: &LoginThrottle) -> Result<(String, bool), AuthFail> {
    throttle.check(client, None)?;
    let stored = store.get_meta("auth_hash")?;
    let (ok, must_change) = match &stored {
        None => (ct_eq(password.as_bytes(), DEFAULT_PASSWORD.as_bytes()), true),
        Some(h) => (check_password(password, h), false),
    };
    if !ok {
        throttle.failed(client, None);
        return Err(ApiError::new("Wrong password.", 401).into());
    }
    throttle.succeeded(client);
    let token = new_token();
    let t = now();
    let tx = store.db.unchecked_transaction()?;
    tx.execute("DELETE FROM sessions WHERE expires_at < ?", [t])?;
    tx.execute(
        "INSERT INTO sessions(token_hash, created_at, expires_at, must_change, client) VALUES (?, ?, ?, ?, ?)",
        params![token_hash(&token), t, t + (SESSION_DAYS * 86400) as f64, must_change as i64, client],
    )?;
    tx.commit()?;
    Ok((token, must_change))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub must_change: bool,
    pub created_at: f64,
}

/// The session for a cookie token, or None.
pub fn session(store: &Store, token: Option<&str>) -> Result<Option<Session>> {
    let Some(token) = token.filter(|t| !t.is_empty()) else { return Ok(None) };
    let row = db::row(&store.db, "SELECT * FROM sessions WHERE token_hash = ? AND expires_at > ?",
                      params![token_hash(token), now()])?;
    // A session made with the default password stays limited until the password is changed,
    // even if someone else changed it meanwhile.
    Ok(row.map(|r| Session { must_change: r.truthy("must_change"), created_at: r.f("created_at").unwrap_or(0.0) }))
}

pub fn logout(store: &Store, token: Option<&str>) -> Result<()> {
    if let Some(t) = token.filter(|t| !t.is_empty()) {
        store.db.execute("DELETE FROM sessions WHERE token_hash = ?", [token_hash(t)])?;
    }
    Ok(())
}

/// Requires a valid session and the current password. Ends every other session.
pub fn change_password(store: &Store, token: Option<&str>, current: &str, new: &str) -> Result<(), AuthFail> {
    if session(store, token)?.is_none() {
        return Err(ApiError::new("Log in first.", 401).into());
    }
    let stored = store.get_meta("auth_hash")?;
    let ok = match &stored {
        None => ct_eq(current.as_bytes(), DEFAULT_PASSWORD.as_bytes()),
        Some(h) => check_password(current, h),
    };
    if !ok {
        return Err(ApiError::new("Current password is wrong.", 403).into());
    }
    if new.chars().count() < MIN_PASSWORD_LEN {
        return Err(ApiError::new(format!("New password must be at least {MIN_PASSWORD_LEN} characters."), 400).into());
    }
    if new == DEFAULT_PASSWORD {
        return Err(ApiError::new("Choose a password other than the default.", 400).into());
    }
    if new == current {
        return Err(ApiError::new("New password is the same as the current one.", 400).into());
    }
    let th = token_hash(token.unwrap_or(""));
    let tx = store.db.unchecked_transaction()?;
    tx.execute("INSERT OR REPLACE INTO meta(key, value) VALUES ('auth_hash', ?)", [hash_password(new)])?;
    tx.execute("DELETE FROM sessions WHERE token_hash != ?", [&th])?;
    tx.execute("UPDATE sessions SET must_change = 0 WHERE token_hash = ?", [&th])?;
    tx.commit()?;
    Ok(())
}

pub fn reset_password(store: &Store) -> Result<()> {
    let tx = store.db.unchecked_transaction()?;
    tx.execute("DELETE FROM meta WHERE key = 'auth_hash'", [])?;
    tx.execute("DELETE FROM sessions", [])?;
    tx.commit()?;
    Ok(())
}
