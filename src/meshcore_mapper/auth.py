"""Login for the send features. Viewing needs no login.

- One shared password. Until it is changed, the default is DEFAULT_PASSWORD and a session
  created with it may do nothing except change the password.
- The password is stored only as a scrypt hash (meta key `auth_hash`).
- Sessions: random token in an HttpOnly, SameSite=Strict cookie; only a SHA-256 of the token
  is stored (table `sessions`), so a copy of the database does not contain usable sessions.
- Failed logins are rate limited per client address.
- `reset_password()` (CLI: `meshcore-mapper reset-password`) returns to the default password
  and ends all sessions.
"""

from __future__ import annotations

import hashlib
import hmac
import secrets
import threading
import time

from .store import Store

DEFAULT_PASSWORD = "meshcore-mapper"
MIN_PASSWORD_LEN = 10
SESSION_DAYS = 30
COOKIE = "mm_session"

# scrypt cost: ~16 MB memory and ~50 ms per hash; fine for a handful of logins.
_N, _R, _P = 2**14, 8, 1

# Failed-login throttling (per process; the web service is one process).
MAX_FAILURES = 5
FAILURE_WINDOW = 300  # seconds
LOCKOUT = 300  # seconds


class AuthError(Exception):
    def __init__(self, message: str, status: int = 401):
        super().__init__(message)
        self.status = status


def hash_password(password: str) -> str:
    salt = secrets.token_bytes(16)
    h = hashlib.scrypt(password.encode(), salt=salt, n=_N, r=_R, p=_P, dklen=32)
    return f"scrypt${_N}${_R}${_P}${salt.hex()}${h.hex()}"


def check_password(password: str, stored: str) -> bool:
    try:
        algo, n, r, p, salt, h = stored.split("$")
        if algo != "scrypt":
            return False
        got = hashlib.scrypt(password.encode(), salt=bytes.fromhex(salt), n=int(n), r=int(r), p=int(p), dklen=32)
        return hmac.compare_digest(got.hex(), h)
    except (ValueError, TypeError):
        return False


def _token_hash(token: str) -> str:
    return hashlib.sha256(token.encode()).hexdigest()


def password_is_default(store: Store) -> bool:
    return store.get_meta("auth_hash") is None


class LoginThrottle:
    def __init__(self) -> None:
        self._fails: dict[str, list[float]] = {}
        self._locked_until: dict[str, float] = {}
        self._lock = threading.Lock()

    def check(self, client: str, now: float | None = None) -> None:
        now = now or time.time()
        with self._lock:
            until = self._locked_until.get(client, 0)
            if until > now:
                raise AuthError(f"Too many failed logins. Try again in {int(until - now) + 1} s.", 429)

    def failed(self, client: str, now: float | None = None) -> None:
        now = now or time.time()
        with self._lock:
            recent = [t for t in self._fails.get(client, []) if now - t < FAILURE_WINDOW] + [now]
            self._fails[client] = recent
            if len(recent) >= MAX_FAILURES:
                self._locked_until[client] = now + LOCKOUT
                self._fails[client] = []

    def succeeded(self, client: str) -> None:
        with self._lock:
            self._fails.pop(client, None)


def login(store: Store, password: str, client: str, throttle: LoginThrottle) -> tuple[str, bool]:
    """Returns (session token, must_change). Raises AuthError."""
    throttle.check(client)
    stored = store.get_meta("auth_hash")
    if stored is None:
        ok = hmac.compare_digest(password.encode(), DEFAULT_PASSWORD.encode())
        must_change = True
    else:
        ok = check_password(password, stored)
        must_change = False
    if not ok:
        throttle.failed(client)
        raise AuthError("Wrong password.")
    throttle.succeeded(client)
    token = secrets.token_urlsafe(32)
    now = time.time()
    with store.db:
        store.db.execute("DELETE FROM sessions WHERE expires_at < ?", (now,))
        store.db.execute(
            "INSERT INTO sessions(token_hash, created_at, expires_at, must_change, client) VALUES (?, ?, ?, ?, ?)",
            (_token_hash(token), now, now + SESSION_DAYS * 86400, int(must_change), client),
        )
    return token, must_change


def session(store: Store, token: str | None) -> dict | None:
    """The session for a cookie token, or None."""
    if not token:
        return None
    row = store.db.execute(
        "SELECT * FROM sessions WHERE token_hash = ? AND expires_at > ?", (_token_hash(token), time.time())
    ).fetchone()
    if not row:
        return None
    # A session made with the default password stays limited until the password is changed,
    # even if someone else changed it meanwhile.
    return {"must_change": bool(row["must_change"]), "created_at": row["created_at"]}


def logout(store: Store, token: str | None) -> None:
    if token:
        with store.db:
            store.db.execute("DELETE FROM sessions WHERE token_hash = ?", (_token_hash(token),))


def change_password(store: Store, token: str | None, current: str, new: str) -> None:
    """Requires a valid session and the current password. Ends every other session."""
    if not session(store, token):
        raise AuthError("Log in first.")
    stored = store.get_meta("auth_hash")
    ok = hmac.compare_digest(current.encode(), DEFAULT_PASSWORD.encode()) if stored is None else check_password(current, stored)
    if not ok:
        raise AuthError("Current password is wrong.", 403)
    if len(new) < MIN_PASSWORD_LEN:
        raise AuthError(f"New password must be at least {MIN_PASSWORD_LEN} characters.", 400)
    if new == DEFAULT_PASSWORD:
        raise AuthError("Choose a password other than the default.", 400)
    if new == current:
        raise AuthError("New password is the same as the current one.", 400)
    th = _token_hash(token)
    with store.db:
        store.db.execute("INSERT OR REPLACE INTO meta(key, value) VALUES ('auth_hash', ?)", (hash_password(new),))
        store.db.execute("DELETE FROM sessions WHERE token_hash != ?", (th,))
        store.db.execute("UPDATE sessions SET must_change = 0 WHERE token_hash = ?", (th,))


def reset_password(store: Store) -> None:
    with store.db:
        store.db.execute("DELETE FROM meta WHERE key = 'auth_hash'")
        store.db.execute("DELETE FROM sessions")
