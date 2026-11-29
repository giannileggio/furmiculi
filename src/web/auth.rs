//! Who may talk to the dashboard: the bearer token a remote bind needs, the
//! `Host` allowlist, the `Origin` and per-run token a POST needs, and the
//! short-lived session cookie that saves a remote browser from carrying the
//! token in the URL.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tiny_http::Method;

use super::Ctx;
use super::routes::{is_page, query_param};

use crate::home::{contract_tilde, expand_tilde};

pub(super) const TOKEN_HEADER: &str = "X-Furmi-Token";

/// The cookie a remote bind hands the browser in exchange for a first load
/// carrying `?token=`. It holds a random session id, never the token itself,
/// so a copy of it (history sync, a screen share) is worth minutes, not a
/// month, and says nothing about the master token.
pub(super) const SESSION_COOKIE: &str = "furmi_session";

/// The cookie earlier versions set, holding the master token for 30 days. It
/// is no longer read; page loads tell the browser to throw it away.
pub(super) const LEGACY_TOKEN_COOKIE: &str = "furmi_token";

/// How long a session lives past its last request. Every request through the
/// server (and the page's keepalive) pushes it out again, in the browser's
/// cookie and in the server's table.
pub(super) const SESSION_TTL: Duration = Duration::from_secs(15 * 60);

/// A loopback dashboard's sessions last much longer, and are kept across a
/// restart (see [`Sessions::kept_in`]): the browser is on the machine the
/// files are on, so the session is no more exposed than they are, and signing
/// in again after every `furmi restart` would only teach people to turn the
/// gate off.
pub(super) const LOCAL_SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// A remote browser that ticked "Keep me signed in" gets this instead of
/// [`SESSION_TTL`], and is kept across restarts. Never the default: over
/// plain HTTP a copied cookie is worth as long as its session.
pub(super) const REMEMBER_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How long a link that adds a device works. It works once.
pub(super) const INVITE_TTL: Duration = Duration::from_secs(5 * 60);

/// Unused device links kept at once; the soonest to expire makes room.
const MAX_INVITES: usize = 8;

/// How stale the saved copy of a kept session's expiry may get before a
/// request writes it again.
const SAVE_EVERY: Duration = Duration::from_secs(10 * 60);

/// Sessions kept at once; the soonest to expire makes room for a new one.
const MAX_SESSIONS: usize = 64;

struct Session {
    expires: Instant,
    /// How long it lasts without a request.
    ttl: Duration,
    /// What the page sends as `X-Furmi-Token` (and as its bearer): the page
    /// is served this instead of the master token, so it dies with the session.
    page_token: String,
}

/// A link that signs another device in, until it is used or runs out.
struct Invite {
    expires: Instant,
    /// The session that made it, so signing that one out takes it back.
    from: Option<String>,
    /// Whether the new device may ask to be remembered: only if whoever made
    /// the link was, so a short session can't be turned into a long one.
    may_remember: bool,
}

/// The sessions the dashboard has handed out. In memory, except the long ones
/// where there is a [`Store`] for them: restarting the server (which is also
/// how a changed token file is picked up) drops the rest.
pub(super) struct Sessions {
    ttl: Duration,
    /// How long a long session lasts: the ones the store keeps.
    kept_ttl: Duration,
    map: Mutex<HashMap<String, Session>>,
    invites: Mutex<HashMap<String, Invite>>,
    store: Option<Store>,
}

/// Where the long sessions are kept across restarts.
struct Store {
    path: std::path::PathBuf,
    /// The file's first line, naming (by hash) the token these sessions were
    /// made with: another token's sessions are not read back.
    stamp: Option<String>,
    saved: Mutex<Instant>,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn token_stamp(token: &str) -> String {
    let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, token.as_bytes());
    let hex: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("token {hex}")
}

impl Sessions {
    pub(super) fn new(ttl: Duration) -> Self {
        Sessions {
            ttl,
            kept_ttl: ttl,
            map: Mutex::new(HashMap::new()),
            invites: Mutex::new(HashMap::new()),
            store: None,
        }
    }

    /// Sessions that all outlive the server (a loopback dashboard's): read
    /// from `path` now, and written back there (0600) as they are opened and
    /// used. One line each: the id, the page token and when it expires, in
    /// Unix seconds.
    pub(super) fn kept_in(ttl: Duration, path: std::path::PathBuf, now: Instant) -> Self {
        Self::load(ttl, ttl, path, None, now)
    }

    /// A remote bind's: short and in memory, except the ones asked to be
    /// remembered, which are kept in `path` for as long as `token` is the
    /// dashboard's token.
    pub(super) fn remote(path: std::path::PathBuf, token: &str, now: Instant) -> Self {
        let stamp = Some(token_stamp(token));
        Self::load(SESSION_TTL, REMEMBER_TTL, path, stamp, now)
    }

    fn load(
        ttl: Duration,
        kept_ttl: Duration,
        path: std::path::PathBuf,
        stamp: Option<String>,
        now: Instant,
    ) -> Self {
        let mut map = HashMap::new();
        let wall = unix_now();
        let mut text = std::fs::read_to_string(&path).unwrap_or_default();
        if let Some(stamp) = &stamp
            && !text.is_empty()
            && text.lines().next() != Some(stamp.as_str())
        {
            // Removed, not just skipped, so going back to the old token
            // later doesn't bring its sessions back.
            let _ = std::fs::remove_file(&path);
            text.clear();
        }
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(id), Some(page_token), Some(expires)) =
                (parts.next(), parts.next(), parts.next())
                && let Ok(expires) = expires.parse::<u64>()
                && expires > wall
            {
                map.insert(
                    id.to_string(),
                    Session {
                        expires: now
                            + Duration::from_secs((expires - wall).min(kept_ttl.as_secs())),
                        ttl: kept_ttl,
                        page_token: page_token.to_string(),
                    },
                );
            }
        }
        Sessions {
            ttl,
            kept_ttl,
            map: Mutex::new(map),
            invites: Mutex::new(HashMap::new()),
            store: Some(Store {
                path,
                stamp,
                saved: Mutex::new(now),
            }),
        }
    }

    /// Writes the kept sessions out. Best-effort: a session that can't be
    /// saved still works until the server stops.
    fn save(&self, map: &HashMap<String, Session>, now: Instant) {
        use std::os::unix::fs::OpenOptionsExt;
        let Some(Store { path, stamp, saved }) = &self.store else {
            return;
        };
        let wall = unix_now();
        let header = stamp.iter().map(|s| format!("{s}\n"));
        let lines = map
            .iter()
            .filter(|(_, s)| s.ttl == self.kept_ttl)
            .map(|(id, s)| {
                let left = s.expires.saturating_duration_since(now).as_secs();
                format!("{id} {} {}\n", s.page_token, wall + left)
            });
        let text: String = header.chain(lines).collect();
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut f| f.write_all(text.as_bytes()))
            .and_then(|()| std::fs::rename(&tmp, path));
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        *saved.lock().unwrap_or_else(|e| e.into_inner()) = now;
    }

    /// Ends every session: what "Sign out everywhere" does.
    pub(super) fn clear(&self, now: Instant) {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        map.clear();
        self.save(&map, now);
        self.invites().clear();
    }

    /// Ends one session.
    pub(super) fn close(&self, id: &str, now: Instant) {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(id);
        self.save(&map, now);
        self.invites().retain(|_, i| i.from.as_deref() != Some(id));
    }

    /// The `Set-Cookie` value for one of these sessions.
    pub(super) fn cookie(&self, id: &str, secure: bool) -> String {
        let map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        cookie_for(id, map.get(id).map_or(self.ttl, |s| s.ttl), secure)
    }

    /// Was this session asked to be remembered (or is every one)?
    pub(super) fn is_kept(&self, id: &str) -> bool {
        let map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        map.get(id).is_some_and(|s| s.ttl == self.kept_ttl)
    }

    fn invites(&self) -> std::sync::MutexGuard<'_, HashMap<String, Invite>> {
        self.invites.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A code that signs one more device in, once, within [`INVITE_TTL`].
    pub(super) fn invite(
        &self,
        from: Option<&str>,
        may_remember: bool,
        now: Instant,
    ) -> Result<String> {
        let code = random_token()?;
        let mut invites = self.invites();
        invites.retain(|_, i| i.expires > now);
        while invites.len() >= MAX_INVITES {
            let Some(oldest) = invites
                .iter()
                .min_by_key(|(_, i)| i.expires)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            invites.remove(&oldest);
        }
        invites.insert(
            code.clone(),
            Invite {
                expires: now + INVITE_TTL,
                from: from.map(str::to_string),
                may_remember,
            },
        );
        Ok(code)
    }

    /// Whether `code` still works, without using it up: `Some(may_remember)`.
    pub(super) fn invited(&self, code: &str, now: Instant) -> Option<bool> {
        self.invites()
            .get(code)
            .filter(|i| i.expires > now)
            .map(|i| i.may_remember)
    }

    /// Uses `code` up, answering like [`Sessions::invited`].
    pub(super) fn redeem(&self, code: &str, now: Instant) -> Option<bool> {
        self.invites()
            .remove(code)
            .filter(|i| i.expires > now)
            .map(|i| i.may_remember)
    }

    /// A fresh session: its id (for the cookie) and its page token.
    pub(super) fn open(&self, now: Instant) -> Result<(String, String)> {
        self.open_for(self.ttl, now)
    }

    /// A session that is remembered: it lasts longer and survives a restart.
    pub(super) fn open_kept(&self, now: Instant) -> Result<(String, String)> {
        self.open_for(self.kept_ttl, now)
    }

    fn open_for(&self, ttl: Duration, now: Instant) -> Result<(String, String)> {
        let (id, page_token) = (random_token()?, random_token()?);
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, s| s.expires > now);
        while map.len() >= MAX_SESSIONS {
            let Some(oldest) = map
                .iter()
                .min_by_key(|(_, s)| s.expires)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            map.remove(&oldest);
        }
        map.insert(
            id.clone(),
            Session {
                expires: now + ttl,
                ttl,
                page_token: page_token.clone(),
            },
        );
        self.save(&map, now);
        Ok((id, page_token))
    }

    /// If `id` is a live session: pushes its expiry out and returns its page token.
    pub(super) fn touch(&self, id: &str, now: Instant) -> Option<String> {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        let session = map.get_mut(id)?;
        if session.expires <= now {
            map.remove(id);
            return None;
        }
        session.expires = now + session.ttl;
        let page_token = session.page_token.clone();
        if let Some(Store { saved, .. }) = &self.store {
            let stale = now
                .saturating_duration_since(*saved.lock().unwrap_or_else(|e| e.into_inner()))
                >= SAVE_EVERY;
            if stale {
                self.save(&map, now);
            }
        }
        Some(page_token)
    }
}

/// How a request got past the gate.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Access {
    /// Loopback, or the master token as a bearer.
    Open,
    /// A page GET carrying `?token=`: to be traded for a session.
    Exchange,
    /// A live session cookie; the session's page token comes along.
    Session {
        id: String,
        page_token: String,
    },
    Denied,
}

/// Same string, without telling an attacker where it first differs: all
/// bytes are folded into one number in the same time either way.
pub(super) fn same_token(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        diff |= a.get(i).unwrap_or(&0) ^ b.get(i).unwrap_or(&0);
    }
    diff == 0
}

/// 128 random bits from the OS, hex-encoded.
pub(super) fn random_token() -> Result<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .context("reading /dev/urandom for the session token")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Reads the token file: one line, trimmed. It should be 0600; a group- or
/// world-readable one is refused, the way a shared secret shouldn't sit.
pub(crate) fn read_token_file(path: &std::path::Path) -> Result<String> {
    use std::os::unix::fs::PermissionsExt;
    let path = &expand_tilde(path);
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading {}", contract_tilde(path)))?;
    let mode = std::fs::metadata(path)
        .with_context(|| format!("checking {}", contract_tilde(path)))?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        anyhow::bail!(
            "{} must be readable only by you (chmod 600): a token the whole group \
             or everyone can read isn't a secret",
            contract_tilde(path)
        );
    }
    let token = raw.trim();
    if token.is_empty() {
        anyhow::bail!(
            "{} is empty: put a token in it (any long random string)",
            contract_tilde(path)
        );
    }
    Ok(token.to_string())
}

/// Creates the token file (0600, 128 random bits) if it isn't there yet. An
/// existing one is left alone, so cookies already handed out keep working.
pub(super) fn ensure_token_file(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if path.exists() {
        return Ok(());
    }
    let token = random_token()?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating {}", contract_tilde(path)))?;
    writeln!(file, "{token}")
        .and_then(|()| file.sync_all())
        .with_context(|| format!("writing {}", contract_tilde(path)))
}

/// The allowlist entry that stands for "any `Host`": for a wide bind whose
/// name browsers will use isn't knowable (a laptop on several networks, a box
/// reached under more than one name). The bearer token still gates every
/// request; the allowlist just stops being the second lock.
pub(super) const ANY_HOST: &str = "*";

pub(crate) fn is_any_host(entry: &str) -> bool {
    entry.trim() == ANY_HOST
}

/// Does a `Host` header match one allowlist entry exactly? An entry may name
/// a port, in which case the port must match too; a bare `host` entry allows
/// any port, like agent-deck's. `*` allows every host.
fn host_allowed(host: &str, allowed: &[String]) -> bool {
    if allowed.iter().any(|entry| is_any_host(entry)) {
        return true;
    }
    let (host, port) = split_authority(host);
    allowed.iter().any(|entry| {
        let (entry_host, entry_port) = split_authority(entry);
        host.eq_ignore_ascii_case(entry_host) && entry_port.is_none_or(|p| Some(p) == port)
    })
}

/// A request's `Origin` matching the allowlist (scheme http or https).
fn origin_allowed(origin: &str, allowed: &[String]) -> bool {
    (["http://", "https://"]).into_iter().any(|scheme| {
        origin
            .strip_prefix(scheme)
            .is_some_and(|a| host_allowed(a, allowed))
    })
}

/// An authority, `host:port` or `[h:…]:port`, split into its host and port.
/// (IPv6 without a port and with no bracket is not split.)
pub(super) fn split_authority(authority: &str) -> (&str, Option<&str>) {
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some((host, tail)) = rest.split_once(']') {
            return (host, tail.strip_prefix(':').filter(|p| !p.is_empty()));
        }
        return (authority, None);
    }
    match authority.rsplit_once(':') {
        Some((host, port))
            if !host.contains(':')
                && !port.is_empty()
                && port.chars().all(|c| c.is_ascii_digit()) =>
        {
            (host, Some(port))
        }
        _ => (authority, None),
    }
}

/// `host`, `host:port` or `[::1]:port`: is the host part a loopback name?
pub(crate) fn is_loopback_authority(authority: &str) -> bool {
    let host = match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// `http://127.0.0.1:7433` and the like. (`null`, sent by sandboxed or
/// cross-site contexts, is not.)
fn is_loopback_origin(origin: &str) -> bool {
    origin
        .strip_prefix("http://")
        .is_some_and(is_loopback_authority)
}

/// Which `Host` headers this server accepts: loopback names for a loopback
/// bind, exact allowlist entries for a remote one.
pub(super) fn hosts_ok(ctx: &Ctx, host: &str) -> bool {
    if ctx.remote {
        host_allowed(host, &ctx.allowed_hosts)
    } else {
        is_loopback_authority(host)
    }
}

/// Which `Origin` headers a POST accepts: loopback for either mode; a remote
/// bind additionally accepts an origin whose host is on its allowlist (the
/// dashboard page itself, loaded from `http://tools.example:7433`).
pub(super) fn origins_ok(ctx: &Ctx, origin: &str) -> bool {
    is_loopback_origin(origin) || (ctx.remote && origin_allowed(origin, &ctx.allowed_hosts))
}

/// The gate for a remote bind: the master token as `Authorization: Bearer <t>`
/// on any route; a page GET carrying it as `?token=` (to be exchanged for a
/// session, see [`Access::Exchange`]); or a live session cookie. Nothing to
/// check on a loopback bind.
pub(super) fn authenticate(
    ctx: &Ctx,
    sessions: &Sessions,
    method: &Method,
    url: &str,
    authorization: Option<&str>,
    cookie: Option<&str>,
    now: Instant,
) -> Access {
    if !ctx.gated {
        return Access::Open;
    }
    let path = url.split('?').next().unwrap_or("");
    // The ant, and its dark twin: artwork already in the repository, and what
    // the refusal page is decorated with, so it can't sit behind the gate the
    // page explains.
    if matches!(path, "/logo.png" | "/logo-dark.png") {
        return Access::Open;
    }
    if let Some(supplied) = authorization.and_then(|a| a.strip_prefix("Bearer "))
        && same_token(supplied, &ctx.token)
    {
        return Access::Open;
    }
    if *method == Method::Get
        && is_page(&segments(path))
        && query_param(url, "token").is_some_and(|t| same_token(t, &ctx.token))
    {
        return Access::Exchange;
    }
    // (The page's own bearer is its session's page token, which only means
    // something next to the cookie, so a bearer that isn't the master falls
    // through to the cookie.)
    cookie
        .and_then(|c| cookie_value(c, SESSION_COOKIE))
        .and_then(|id| {
            sessions.touch(id, now).map(|page_token| Access::Session {
                id: id.to_string(),
                page_token,
            })
        })
        .unwrap_or(Access::Denied)
}

fn segments(path: &str) -> Vec<&str> {
    path.split('/').filter(|s| !s.is_empty()).collect()
}

/// Where an exchanged page load goes next: the same page without `token`.
/// Rebuilt from the path's segments, so it is always a plain local path.
pub(super) fn stripped_location(url: &str) -> String {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let mut out = format!("/{}", segments(path).join("/"));
    let rest: Vec<&str> = query
        .split('&')
        .filter(|p| !p.is_empty() && !matches!(p.split('=').next(), Some("token" | "pair")))
        .collect();
    if !rest.is_empty() {
        out.push('?');
        out.push_str(&rest.join("&"));
    }
    out
}

/// The `Set-Cookie` value for a session; `Secure` when the request came in
/// over TLS (a proxy says so with `X-Forwarded-Proto: https`; the server
/// itself speaks plain HTTP, so a LAN bind without a proxy can't have it).
#[cfg(test)]
pub(super) fn session_cookie(id: &str, secure: bool) -> String {
    cookie_for(id, SESSION_TTL, secure)
}

fn cookie_for(id: &str, ttl: Duration, secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}={id}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}",
        ttl.as_secs(),
        if secure { "; Secure" } else { "" }
    )
}

/// The secret a loopback dashboard asks a browser for, once: a file only you
/// can read, made the first time it's needed. `furmi open` reads it to open
/// the dashboard already signed in.
pub(crate) fn local_token(home: &crate::home::Home) -> Result<String> {
    let path = home.root().join(".local-token");
    ensure_token_file(&path)?;
    read_token_file(&path)
}

/// Tells the browser to forget the 30-day cookie older versions set.
pub(super) fn legacy_cookie_expiry() -> String {
    format!("{LEGACY_TOKEN_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0")
}

/// Tells the browser to forget a session cookie that names no live session
/// (idled out, or dropped when the dashboard restarted), so the refusal page
/// isn't followed by a reload that sends the same dead cookie again.
pub(super) fn dead_session_cookie_expiry() -> String {
    format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0")
}

/// Did the request carry a session cookie at all? A dead one is a different
/// thing to say than none: "paste it again", not "you never did".
pub(super) fn had_session(cookie: Option<&str>) -> bool {
    cookie.is_some_and(|c| {
        cookie_value(c, SESSION_COOKIE).is_some() || cookie_value(c, LEGACY_TOKEN_COOKIE).is_some()
    })
}

/// Was the request made over TLS, going by the proxy's `X-Forwarded-Proto`?
pub(super) fn forwarded_https(proto: Option<&str>) -> bool {
    proto.is_some_and(|p| {
        p.split(',')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("https")
    })
}

/// One `name` from a `Cookie` header, if it's there (the first match wins).
fn cookie_value<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.split(';').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key.trim() == name)
            .then(|| value.trim())
            .filter(|v| !v.is_empty())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_hex() {
        let (a, b) = (random_token().unwrap(), random_token().unwrap());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn token_equality_is_exact_and_whole_string() {
        assert!(same_token("abc", "abc"));
        assert!(!same_token("abc", "abd"));
        assert!(!same_token("abc", "abcd"));
        assert!(!same_token("abcd", "abc"));
        assert!(!same_token("", "a"));
        assert!(same_token("", ""));
    }

    #[test]
    fn the_session_cookie_is_found_among_the_others() {
        assert_eq!(
            cookie_value("furmi_session=abc", SESSION_COOKIE),
            Some("abc")
        );
        assert_eq!(
            cookie_value("other=1; furmi_session=abc; third=2", SESSION_COOKIE),
            Some("abc")
        );
        assert_eq!(
            cookie_value(" furmi_session = abc ", SESSION_COOKIE),
            Some("abc")
        );
        assert_eq!(cookie_value("other=1", SESSION_COOKIE), None);
        assert_eq!(cookie_value("furmi_session=", SESSION_COOKIE), None);
        assert_eq!(cookie_value("furmi_session", SESSION_COOKIE), None);
        assert_eq!(cookie_value("furmi_sessions=abc", SESSION_COOKIE), None);
        assert_eq!(cookie_value("", SESSION_COOKIE), None);
    }

    #[test]
    fn a_cookie_that_named_a_session_is_told_apart_from_none() {
        assert!(!had_session(None));
        assert!(!had_session(Some("other=1")));
        assert!(had_session(Some("furmi_session=gone")));
        assert!(had_session(Some("a=1; furmi_session=gone; b=2")));
        // The retired 30-day cookie is still a cookie to throw away, not a
        // first visit: the page says "expired", which is what it is.
        assert!(had_session(Some("furmi_token=old")));
        assert_eq!(
            dead_session_cookie_expiry(),
            "furmi_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"
        );
    }

    #[test]
    fn the_page_artwork_needs_no_token() {
        let (_dir, home) = home();
        let ctx = remote_ctx(&home, "master");
        let sessions = Sessions::new(SESSION_TTL);
        let now = Instant::now();
        for path in ["/logo.png", "/logo-dark.png"] {
            assert_eq!(
                authenticate(&ctx, &sessions, &Method::Get, path, None, None, now),
                Access::Open,
                "{path}"
            );
        }
        // Only those two, and only those two (a query is ignored, as it is
        // when the route matches).
        for path in ["/logo.pngs", "/logo", "/logo.png/"] {
            assert_eq!(
                authenticate(&ctx, &sessions, &Method::Get, path, None, None, now),
                Access::Denied,
                "{path}"
            );
        }
    }

    fn remote_ctx<'a>(home: &'a crate::home::Home, token: &str) -> Ctx<'a> {
        Ctx {
            home,
            token: token.to_string(),
            index: String::new(),
            cwd_repo: None,
            remote: true,
            gated: true,
            allowed_hosts: vec!["*".to_string()],
            peer: false,
            token_from: None,
        }
    }

    fn home() -> (tempfile::TempDir, crate::home::Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = crate::home::Home::resolve(Some(dir.path().to_path_buf())).unwrap();
        (dir, home)
    }

    #[test]
    fn the_token_is_traded_for_a_session_that_expires() {
        let (_dir, home) = home();
        let ctx = remote_ctx(&home, "master");
        let sessions = Sessions::new(SESSION_TTL);
        let now = Instant::now();
        let auth = |url: &str, cookie: Option<&str>, at: Instant| {
            authenticate(&ctx, &sessions, &Method::Get, url, None, cookie, at)
        };

        // No credentials, a wrong token, or the token on a non-page route.
        assert_eq!(auth("/", None, now), Access::Denied);
        assert_eq!(auth("/?token=nope", None, now), Access::Denied);
        assert_eq!(auth("/api/state?token=master", None, now), Access::Denied);
        // The right one on a page is exchanged...
        assert_eq!(auth("/?token=master", None, now), Access::Exchange);
        // ...for a session, which then carries the request.
        let (id, page_token) = sessions.open(now).unwrap();
        assert_ne!(id, "master");
        let cookie = format!("{SESSION_COOKIE}={id}");
        let live = Access::Session {
            id: id.clone(),
            page_token,
        };
        assert_eq!(auth("/api/state", Some(&cookie), now), live);
        // The old cookie, holding the master token, no longer opens anything.
        assert_eq!(auth("/", Some("furmi_token=master"), now), Access::Denied);
        // Each request pushes the expiry out; idle past the TTL ends it.
        let step = SESSION_TTL - Duration::from_secs(1);
        assert_eq!(auth("/", Some(&cookie), now + step), live);
        assert_eq!(auth("/", Some(&cookie), now + step * 2), live);
        let idle = now + step * 2 + SESSION_TTL;
        assert_eq!(auth("/", Some(&cookie), idle), Access::Denied);
        // Gone for good, not just late.
        assert_eq!(auth("/", Some(&cookie), now), Access::Denied);
    }

    #[test]
    fn the_bearer_and_loopback_still_open_everything() {
        let (_dir, home) = home();
        let ctx = remote_ctx(&home, "master");
        let sessions = Sessions::new(SESSION_TTL);
        let now = Instant::now();
        let get = |authz| {
            authenticate(
                &ctx,
                &sessions,
                &Method::Get,
                "/api/state",
                authz,
                None,
                now,
            )
        };
        assert_eq!(get(Some("Bearer master")), Access::Open);
        assert_eq!(get(Some("Bearer wrong")), Access::Denied);
        assert_eq!(get(Some("master")), Access::Denied);

        // `[web] trust_local`: a loopback bind that asks nobody to sign in.
        let loopback = Ctx {
            remote: false,
            gated: false,
            ..remote_ctx(&home, "x")
        };
        // The default loopback bind is gated like a remote one.
        let gated = Ctx {
            remote: false,
            ..remote_ctx(&home, "local")
        };
        let ask = |auth| {
            authenticate(
                &gated,
                &sessions,
                &Method::Get,
                "/api/state",
                auth,
                None,
                now,
            )
        };
        assert_eq!(ask(None), Access::Denied);
        assert_eq!(ask(Some("Bearer local")), Access::Open);
        assert_eq!(
            authenticate(
                &loopback,
                &sessions,
                &Method::Get,
                "/api/state",
                None,
                None,
                now
            ),
            Access::Open
        );
    }

    #[test]
    fn a_restart_with_a_new_token_drops_every_session() {
        let (_dir, home) = home();
        let now = Instant::now();
        let old = (remote_ctx(&home, "old"), Sessions::new(SESSION_TTL));
        let (id, _) = old.1.open(now).unwrap();
        let cookie = format!("{SESSION_COOKIE}={id}");
        // The rotated token is a new server with an empty table.
        let new = (remote_ctx(&home, "new"), Sessions::new(SESSION_TTL));
        let get = |(ctx, sessions): &(Ctx, Sessions)| {
            authenticate(ctx, sessions, &Method::Get, "/", None, Some(&cookie), now)
        };
        assert_ne!(get(&old), Access::Denied);
        assert_eq!(get(&new), Access::Denied);
        assert_eq!(
            authenticate(&new.0, &new.1, &Method::Get, "/?token=old", None, None, now),
            Access::Denied
        );
    }

    #[test]
    fn a_remembered_session_outlives_a_restart_until_the_token_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".web-sessions-remote");
        let now = Instant::now();
        let first = Sessions::remote(path.clone(), "master", now);
        let (short, _) = first.open(now).unwrap();
        let (kept, page_token) = first.open_kept(now).unwrap();
        assert!(first.cookie(&short, false).ends_with("Max-Age=900"));
        assert!(first.cookie(&kept, false).ends_with("Max-Age=2592000"));
        assert!(first.is_kept(&kept) && !first.is_kept(&short));
        // The token itself is never written next to them.
        assert!(!std::fs::read_to_string(&path).unwrap().contains("master"));
        // Idle past the short TTL: only the remembered one is left.
        let later = now + SESSION_TTL;
        assert_eq!(first.touch(&short, later), None);
        assert_eq!(first.touch(&kept, later), Some(page_token.clone()));

        let restarted = Sessions::remote(path.clone(), "master", now);
        assert_eq!(restarted.touch(&short, now), None);
        assert_eq!(restarted.touch(&kept, now), Some(page_token));
        assert!(restarted.is_kept(&kept));

        let rotated = Sessions::remote(path.clone(), "another", now);
        assert_eq!(rotated.touch(&kept, now), None);
        // Going back to the old token doesn't bring them back.
        let back = Sessions::remote(path, "master", now);
        assert_eq!(back.touch(&kept, now), None);
    }

    #[test]
    fn a_device_link_works_once_and_only_for_a_while() {
        let sessions = Sessions::new(SESSION_TTL);
        let now = Instant::now();
        let code = sessions.invite(None, false, now).unwrap();
        // Looking at it (what opening the link does) doesn't use it up.
        assert_eq!(sessions.invited(&code, now), Some(false));
        assert_eq!(sessions.redeem(&code, now), Some(false));
        assert_eq!(sessions.redeem(&code, now), None);

        let late = sessions.invite(None, true, now).unwrap();
        assert_eq!(sessions.redeem(&late, now + INVITE_TTL), None);

        // Signing out whoever made it takes it back; so does "everywhere".
        let (id, _) = sessions.open(now).unwrap();
        let theirs = sessions.invite(Some(&id), false, now).unwrap();
        sessions.close(&id, now);
        assert_eq!(sessions.invited(&theirs, now), None);
        let any = sessions.invite(None, false, now).unwrap();
        sessions.clear(now);
        assert_eq!(sessions.invited(&any, now), None);
    }

    #[test]
    fn sessions_are_capped() {
        let sessions = Sessions::new(SESSION_TTL);
        let now = Instant::now();
        let (first, _) = sessions.open(now).unwrap();
        for i in 1..=MAX_SESSIONS {
            sessions.open(now + Duration::from_secs(i as u64)).unwrap();
        }
        assert!(sessions.touch(&first, now).is_none());
    }

    #[test]
    fn the_exchange_strips_the_token_and_stays_local() {
        assert_eq!(stripped_location("/?token=abc"), "/");
        assert_eq!(
            stripped_location("/tasks/t1?token=abc&x=1"),
            "/tasks/t1?x=1"
        );
        assert_eq!(stripped_location("/?x=1&token=abc&y=2"), "/?x=1&y=2");
        // Never protocol-relative, whatever the path looks like.
        assert_eq!(
            stripped_location("//evil.example/?token=abc"),
            "/evil.example"
        );
        assert_eq!(stripped_location("///?token=abc"), "/");
    }

    #[test]
    fn the_cookie_is_http_only_strict_and_secure_only_over_tls() {
        let plain = session_cookie("id", false);
        assert_eq!(
            plain,
            "furmi_session=id; Path=/; HttpOnly; SameSite=Strict; Max-Age=900"
        );
        assert!(session_cookie("id", true).ends_with("; Secure"));
        assert!(forwarded_https(Some("https")));
        assert!(forwarded_https(Some("HTTPS, http")));
        assert!(!forwarded_https(Some("http")));
        assert!(!forwarded_https(None));
        assert!(legacy_cookie_expiry().contains("Max-Age=0"));
    }

    #[test]
    fn a_star_allows_any_host() {
        let any = vec!["*".to_string()];
        assert!(host_allowed("box.ts.net", &any));
        assert!(host_allowed("box.ts.net:7433", &any));
        assert!(host_allowed("100.64.0.10:7433", &any));
        assert!(host_allowed("anything.at.all", &any));
        // ...for the POST Origin check too, which shares the rule.
        assert!(origin_allowed("http://anything.at.all", &any));
        // And it's only reachable through the allowlist: a loopback bind still
        // checks for a loopback Host.
        assert!(!host_allowed("evil.example", &["box.ts.net".to_string()]));
    }

    #[test]
    fn hosts_match_allowlist_entries_exactly() {
        let allowed = vec![
            "toolnet.example".to_string(),
            "dash.example:8443".to_string(),
        ];
        // A bare-entry host, any port.
        for ok in [
            "toolnet.example",
            "toolnet.example:7433",
            "toolnet.example:1",
        ] {
            assert!(host_allowed(ok, &allowed), "{ok}");
        }
        // An entry with a port: the port must match too.
        for bad in [
            "dash.example:9",
            "dash.example",
            "evil.example",
            "toolnet.evil.example",
            "eviltoolnet.example",
            "",
            "toolnet.example.evil.com",
        ] {
            assert!(!host_allowed(bad, &allowed), "{bad}");
        }
        // An empty allowlist lets nothing through.
        assert!(!host_allowed("toolnet.example", &[]));
    }

    #[test]
    fn origins_match_allowlist_entries_with_a_scheme() {
        let allowed = vec!["toolnet.example".to_string()];
        assert!(origin_allowed("http://toolnet.example:7433", &allowed));
        assert!(origin_allowed("https://toolnet.example", &allowed));
        assert!(!origin_allowed("http://evil.example", &allowed));
        assert!(!origin_allowed("null", &allowed));
        // No scheme, no match.
        assert!(!origin_allowed("toolnet.example", &allowed));
    }

    #[test]
    fn authorities_split_into_host_and_port() {
        assert_eq!(
            split_authority("127.0.0.1:7433"),
            ("127.0.0.1", Some("7433"))
        );
        assert_eq!(
            split_authority("toolnet.example"),
            ("toolnet.example", None)
        );
        assert_eq!(
            split_authority("toolnet.example:8443"),
            ("toolnet.example", Some("8443"))
        );
        assert_eq!(split_authority("[::1]:7433"), ("::1", Some("7433")));
        assert_eq!(split_authority("[::1]"), ("::1", None));
        assert_eq!(split_authority("::1"), ("::1", None));
        assert_eq!(split_authority(""), ("", None));
    }

    #[test]
    fn only_loopback_hosts_and_origins_pass() {
        for ok in ["127.0.0.1", "127.0.0.1:7433", "localhost:80", "[::1]:7433"] {
            assert!(is_loopback_authority(ok), "{ok}");
        }
        for bad in [
            "evil.com",
            "evil.com:7433",
            "127.0.0.1.evil.com",
            "",
            "10.0.0.5:7433",
        ] {
            assert!(!is_loopback_authority(bad), "{bad}");
        }
        assert!(is_loopback_origin("http://localhost:7433"));
        assert!(!is_loopback_origin("https://localhost:7433"));
        assert!(!is_loopback_origin("http://evil.com"));
        assert!(!is_loopback_origin("null"));
    }

    #[test]
    fn kept_sessions_survive_a_restart_and_signing_out_ends_them() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".web-sessions");
        let now = Instant::now();
        let first = Sessions::kept_in(LOCAL_SESSION_TTL, path.clone(), now);
        let (id, page_token) = first.open(now).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");

        // A new server reads them back: same id, same page token.
        let second = Sessions::kept_in(LOCAL_SESSION_TTL, path.clone(), now);
        assert_eq!(second.touch(&id, now), Some(page_token));

        second.clear(now);
        assert_eq!(second.touch(&id, now), None);
        let third = Sessions::kept_in(LOCAL_SESSION_TTL, path, now);
        assert_eq!(third.touch(&id, now), None);
    }
}
