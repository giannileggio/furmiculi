//! `furmi web`: a Sidekiq-style dashboard over the queue, with actions.
//!
//! Serves one HTML shell, two Server-Sent Events streams that push what
//! changes (`/api/events` the page's state, `/api/tasks/<id>/logs/stream` a
//! running task's log), `/api/state` and `/api/tasks/<id>/logs` for the same
//! data as plain requests, `/api/tasks/<id>/{done,fail,cancel,retry}`
//! POST routes that call straight into the same code `furmi done|fail|cancel|retry`
//! use, `POST /api/tasks` to queue a new task (the "New task" form),
//! `POST /api/tasks/<id>/edit` for a task that hasn't started, schedule
//! create/edit/pause/resume/delete under `/api/schedules`, `POST
//! /api/runner/{start,stop,pause,resume}`, and `GET /api/doctor` and `/api/agents` (plus
//! `POST /api/agents/default`) for the setup views.
//!
//! Two ways to listen, both guarded:
//!
//! - **Loopback (the default, `127.0.0.1:<port>`).** A web page you visit can
//!   still send requests there, so every request must carry a loopback `Host`
//!   (defeats DNS rebinding), and POSTs a per-run token that only the
//!   dashboard page itself can read (defeats cross-site forgery) and a
//!   loopback `Origin`, if any.
//! - **Remote (`--listen` with a non-loopback address, e.g. `0.0.0.0:7433`).**
//!   For a headless box reached from browsers on other machines (a tailnet).
//!   Every request — not just POSTs — must carry a shared bearer token
//!   (`Authorization: Bearer …`). The first page load may pass it as
//!   `?token=` instead; the server trades it for a short-lived `HttpOnly`
//!   session cookie and redirects to the address without it, so the token
//!   never stays in the history or the bar (and a refresh still works).
//!   Every `Host` must match one exact `--allowed-host` entry (defeats
//!   DNS rebinding over the wide bind). The per-run POST token and Origin
//!   checks stay on top of the bearer gate. A non-loopback bind refuses to
//!   start without a token and an allowlist.
//!
//! Answering those three things is a chore, so it's asked once: `furmi web
//! --setup` — and the same questions on their own the first time a wide bind
//! is asked for without them — writes them into `[web]` in config.toml (see
//! [`crate::config::Web`]) and creates the token file. Later runs are plain
//! `furmi web`, with flags still winning over the saved answers.
//!
//! Below, the dashboard is split the way its parts divide: `setup` the flags
//! and the saved answers, `auth` who may talk to it, `routes` and `handlers`
//! what it answers, `state` the page's data, `tailnet` the host names to
//! suggest, and `bind`/`detach` where and how it runs.

pub(crate) mod auth;
mod bind;
mod detach;
mod events;
mod handlers;
mod recovery;
mod routes;
mod setup;
mod state;
mod tailnet;
#[cfg(test)]
mod test_support;

pub(crate) use self::auth::is_loopback_authority;
pub(crate) use self::setup::{WebArgs, url_for};
pub(crate) use self::tailnet::tailnet;

use std::io::{IsTerminal, Read};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tiny_http::{Header, Method, Request, Response, Server};

use self::auth::{
    Access, INVITE_TTL, LOCAL_SESSION_TTL, SESSION_TTL, Sessions, TOKEN_HEADER, authenticate,
    dead_session_cookie_expiry, forwarded_https, had_session, hosts_ok, legacy_cookie_expiry,
    origins_ok, random_token, same_token, stripped_location,
};
use self::bind::bind;
use self::detach::{detach, refuse_token_with_detach};
use self::recovery::{Ask, Why};
use self::routes::{is_page, query_param, route};
use self::setup::{Serving, print_remote, setup};

use crate::home::{Home, Launch, contract_tilde};
use crate::run;

const INDEX_HTML: &str = include_str!("../web_dashboard.html");

/// Requests are handled on this many threads, so one slow one (say, an
/// action waiting for the lock) doesn't stall the dashboard's other requests.
const WORKERS: usize = 4;

/// Largest request body read. The biggest thing anyone sends is a task's
/// prompt, and one of those can be pages long; past this the form is refused
/// with a 413 rather than cut short and failed as unreadable.
const MAX_BODY_BYTES: u64 = 1024 * 1024;

struct Ctx<'a> {
    home: &'a Home,
    token: String,
    index: String,
    /// The git repo `furmi web` was started in, offered first in the new-task form.
    cwd_repo: Option<String>,
    /// A non-loopback bind: requests additionally need the bearer token and
    /// an allowlisted `Host`.
    remote: bool,
    /// Requests must carry the bearer or a session cookie: a remote bind, or
    /// a loopback one that asks browsers to sign in (the default).
    gated: bool,
    /// Exact `Host` allowlist for a remote bind.
    allowed_hosts: Vec<String>,
    /// Answering another machine's `furmi node call`: its rows and forms are
    /// this machine's own, never passed on to a third.
    peer: bool,
    /// Where the bearer came from (`~/.furmiculi/web-token`), for the refusal
    /// page that has to say where to find it. Never the token itself.
    token_from: Option<String>,
}

struct Reply {
    status: u16,
    content_type: &'static str,
    body: String,
    /// A binary body (the logo), served as it is. `body` stays empty then.
    asset: Option<&'static [u8]>,
}

fn reply(status: u16, content_type: &'static str, body: impl Into<String>) -> Reply {
    Reply {
        status,
        content_type,
        body: body.into(),
        asset: None,
    }
}

fn json_reply(status: u16, body: String) -> Reply {
    reply(status, "application/json", body)
}

const HTML: &str = "text/html; charset=utf-8";

/// The page a refused browser gets instead of a line of plain text, built out
/// of what the request already said: the address it used, the page it wanted
/// (so a deep link survives the token), and where the token lives.
fn recovery_page(ctx: &Ctx, url: &str, why: Why<'_>) -> String {
    let path = url.split('?').next().unwrap_or("/");
    let action = format!(
        "/{}",
        path.split('/')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("/")
    );
    let open_cmd = ctx
        .token_from
        .as_deref()
        .filter(|from| !from.starts_with('-'))
        .map(|_| open_command(ctx.home));
    recovery::page(&Ask {
        why,
        open_cmd: open_cmd.as_deref(),
        action: &action,
        token_from: ctx.token_from.as_deref(),
        local: !ctx.remote,
        ttl: if ctx.remote {
            SESSION_TTL
        } else {
            LOCAL_SESSION_TTL
        },
    })
}

/// `furmi open --print` as it has to be typed for this home.
fn open_command(home: &Home) -> String {
    if home.is_default() {
        return "furmi open --print".to_string();
    }
    let mut root = contract_tilde(home.root());
    if root.contains(char::is_whitespace) {
        root = format!("'{}'", home.root().display());
    }
    format!("furmi --home {root} open --print")
}

/// The sign-in page's fields, out of its `application/x-www-form-urlencoded`
/// body.
fn form_field(form: &str, name: &str) -> Option<String> {
    form.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| form_decode(value).trim().to_string())
    })
}

/// A QR code of `text` as an SVG, dark on white whatever the page's theme, so
/// a phone's camera can read it.
fn qr_svg(text: &str) -> Result<String> {
    let code = qrcode::QrCode::new(text).map_err(|e| anyhow::anyhow!("making the QR code: {e}"))?;
    Ok(code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(220, 220)
        .build())
}

/// A form field's value as the browser sent it: `+` for a space and `%XX`
/// for anything else that isn't plain.
fn form_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if bytes.get(i + 1..i + 3).is_some() => {
                match std::str::from_utf8(&bytes[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                {
                    Some(b) => {
                        out.push(b);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The `Host` refusal, naming the name that was asked for and the ones allowed.
fn host_refusal<'a>(ctx: &'a Ctx, host: &'a Option<String>) -> Why<'a> {
    Why::Host {
        asked: host.as_deref().unwrap_or(""),
        allowed: &ctx.allowed_hosts,
    }
}

pub fn serve(home: &Home, args: WebArgs) -> Result<()> {
    home.ensure_initialized()?;
    refuse_token_with_detach(&args)?;
    let serving = setup(home, &args)?;
    if args.detach {
        return detach(home, false, args, &serving);
    }
    let (server, serving) = bind(home, &serving, args.replace)?;
    run_server(home, server, &serving, &args, false)
}

/// `furmi start`: the runner and the dashboard in one command. The runner
/// stops when the dashboard does, so there's nothing to clean up.
pub fn start(home: &Home, args: WebArgs) -> Result<()> {
    home.ensure_initialized()?;
    refuse_token_with_detach(&args)?;
    let serving = setup(home, &args)?;
    if args.detach {
        return detach(home, true, args, &serving);
    }
    let (server, serving) = bind(home, &serving, args.replace)?;
    let _runner = if home.runner_alive() {
        println!("The runner is already running.");
        None
    } else {
        Some(spawn_runner(home)?)
    };
    run_server(home, server, &serving, &args, true)
}

fn run_server(
    home: &Home,
    server: Server,
    serving: &Serving,
    args: &WebArgs,
    with_runner: bool,
) -> Result<()> {
    // Record this dashboard (pid and address) for as long as it serves, so a
    // second `furmi web` on the same address can offer to take over instead of
    // just failing. Best-effort: a dashboard deliberately on another address
    // doesn't need the record, and must not fail over it.
    let _record = home
        .claim_dashboard(&serving.addr, &launch_of(args, with_runner))
        .ok();
    // Ctrl-C / SIGTERM request a clean stop: the signal handler only sets a
    // flag, so the request loop is unblocked below instead of dying in the
    // middle of a request.
    run::install_shutdown_handler();
    let server = Arc::new(server);
    // On a remote bind the shared secret is the token: the page holds it in
    // memory (from `?token=` on first load) and sends it as both the bearer
    // and the POST token. On loopback it stays the per-run random token.
    let token = match &serving.bearer {
        Some(b) => b.clone(),
        None => random_token()?,
    };
    let cwd_repo = std::env::current_dir()
        .ok()
        .and_then(|cwd| crate::git::repo_root(&cwd).ok())
        .map(|root| contract_tilde(&root));
    let ctx = Ctx {
        home,
        // A remote page gets its own session's token, filled in per request.
        index: {
            let page = INDEX_HTML
                .replace("__FURMI_VERSION__", crate::version::CURRENT)
                .replace("__FURMI_GATED__", if serving.gated { "1" } else { "" })
                .replace("__FURMI_REMOTE__", if serving.remote { "1" } else { "" });
            if serving.gated {
                page
            } else {
                page.replace("__FURMI_TOKEN__", &token)
            }
        },
        token,
        cwd_repo,
        remote: serving.remote,
        gated: serving.gated,
        allowed_hosts: serving.allowed_hosts.clone(),
        peer: false,
        token_from: serving.token_from.clone(),
    };
    let addr = &serving.addr;
    let url = format!("http://{addr}");
    let tty = std::io::stdout().is_terminal();
    println!("Dashboard: {url}  (Ctrl-C to stop)");
    if serving.remote {
        print_remote(serving, &ctx.token, tty);
    } else if serving.gated {
        println!("  A browser that isn't signed in yet: `furmi open` opens it signed in.");
    }
    // A wide bind has no local browser worth opening; loopback does. The
    // token goes to the browser, never to the terminal or a log.
    if !args.no_open && !serving.remote && tty {
        if serving.gated {
            open_browser(&format!("{url}/?token={}", ctx.token));
        } else {
            open_browser(&url);
        }
    }

    // Unblock every worker once the handler has seen a signal (`unblock`
    // wakes one blocked thread per call).
    let unblocker = {
        let server = Arc::clone(&server);
        std::thread::spawn(move || {
            while !run::shutdown_requested() {
                std::thread::sleep(Duration::from_millis(100));
            }
            for _ in 0..WORKERS {
                server.unblock();
            }
        })
    };
    let ctx = &ctx;
    let sessions = &if serving.remote {
        Sessions::remote(home.web_sessions_remote(), &ctx.token, Instant::now())
    } else if !serving.gated {
        Sessions::new(SESSION_TTL)
    } else {
        Sessions::kept_in(LOCAL_SESSION_TTL, home.web_sessions(), Instant::now())
    };

    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            let server = Arc::clone(&server);
            scope.spawn(move || {
                for request in server.incoming_requests() {
                    handle(ctx, sessions, request, scope);
                }
            });
        }
    });
    let _ = unblocker.join();
    println!("Stopping the dashboard (running tasks keep going in their tmux windows).");
    Ok(())
}

/// How this dashboard was started, as its lock file records it for `furmi
/// restart`. The token itself is never part of it: a token file is recorded by
/// path, and a `--token` only as the fact that there was one.
fn launch_of(args: &WebArgs, with_runner: bool) -> Launch {
    Launch {
        with_runner,
        port: args.port,
        listen: args.listen.clone(),
        token_file: args
            .token_file
            .as_ref()
            .map(|f| std::path::absolute(f).unwrap_or_else(|_| f.clone())),
        allowed_hosts: args.allowed_hosts.clone(),
        inline_token: args.token.is_some(),
    }
}

/// Starts a dashboard in the background the way `launch` records one was
/// started (`furmi restart`). The caller has already stopped the old one.
pub fn relaunch(home: &Home, launch: &Launch) -> Result<()> {
    let args = WebArgs {
        port: launch.port,
        listen: launch.listen.clone(),
        token_file: launch.token_file.clone(),
        token: None,
        allowed_hosts: launch.allowed_hosts.clone(),
        setup: false,
        replace: false,
        no_open: true,
        detach: true,
    };
    let serving = setup(home, &args)?;
    detach(home, launch.with_runner, args, &serving)
}

/// `furmi open`: the running dashboard in a browser, already signed in.
pub fn open(home: &Home, print: bool) -> Result<()> {
    let Some((_, addr)) = home.dashboard() else {
        anyhow::bail!("no dashboard is running: `furmi start` runs the queue and opens it");
    };
    let host = addr.rsplit_once(':').map_or(addr.as_str(), |(h, _)| h);
    if !is_loopback_authority(host) {
        return open_remote(home, &addr, print);
    }
    let web = crate::config::Config::load(&home.config_path())
        .map(|c| c.web)
        .unwrap_or_default();
    let url = if web.trust_local {
        format!("http://{addr}/")
    } else {
        format!("http://{addr}/?token={}", auth::local_token(home)?)
    };
    if print {
        println!("{url}");
    } else {
        println!("Opening http://{addr}/ in your browser.");
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let opened = Command::new(opener)
            .arg(&url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !opened {
            println!(
                "Couldn't start a browser here; `furmi open --print` shows the link to paste."
            );
        }
    }
    Ok(())
}

/// `furmi open` for a dashboard that serves other machines: there is no
/// browser here to open, so it says where to go, and with `--print` gives the
/// link that signs in. The link carries the dashboard's token, which is why it
/// is only printed when asked for.
fn open_remote(home: &Home, addr: &str, print: bool) -> Result<()> {
    // What the running dashboard was started with beats config.toml, the same
    // way its flags did.
    let launch = home
        .dashboard_info()
        .and_then(|d| d.launch)
        .unwrap_or_default();
    let web = crate::config::Config::load(&home.config_path())
        .map(|c| c.web)
        .unwrap_or_default();
    let hosts = if launch.allowed_hosts.is_empty() {
        web.allowed_hosts
    } else {
        launch.allowed_hosts
    };
    let url = hosts.iter().find(|h| !auth::is_any_host(h)).map_or_else(
        || {
            format!(
                "http://<this machine's name>:{}",
                addr.rsplit_once(':').map_or("7433", |(_, p)| p)
            )
        },
        |h| url_for(h, addr),
    );
    if launch.inline_token {
        anyhow::ensure!(
            !print,
            "this dashboard was started with --token, which furmi doesn't keep, so there is \
             no link to print: use that token at {url}/"
        );
        println!(
            "This dashboard serves other machines. Open {url}/ and paste the token it was \
             started with."
        );
        return Ok(());
    }
    let token_file = launch.token_file.or(web.token_file);
    if print {
        let path = token_file.context("no token file is set under [web] in config.toml")?;
        println!("{url}/?token={}", auth::read_token_file(&path)?);
    } else {
        println!(
            "This dashboard serves other machines. `{} --print` gives a link that signs you \
             in, or open {url}/ and paste the token from {}.",
            open_command(home).trim_end_matches(" --print"),
            token_file
                .as_deref()
                .map_or_else(|| "its token file".to_string(), |p| p.display().to_string())
        );
    }
    Ok(())
}

/// A background `furmi run`, stopped when dropped. It's asked to stop
/// (SIGTERM) so it can finish its current pass first; only a runner that
/// doesn't go is killed.
struct RunnerChild(Child);

impl Drop for RunnerChild {
    fn drop(&mut self) {
        // SAFETY: plain kill(2) on the child we spawned.
        let asked = i32::try_from(self.0.id())
            .map(|pid| unsafe { libc::kill(pid, libc::SIGTERM) } == 0)
            .unwrap_or(false);
        if asked {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if self.0.try_wait().ok().flatten().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_runner(home: &Home) -> Result<RunnerChild> {
    let exe = crate::exe::path().context("finding the furmi binary to start the runner")?;
    let child = Command::new(exe)
        .arg("--home")
        .arg(home.root())
        .arg("run")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("starting the runner")?;
    println!(
        "Runner started (it logs to {})",
        contract_tilde(&home.runner_log())
    );
    Ok(RunnerChild(child))
}

/// Opens `url` in the default browser, if this machine has a way to. Never
/// an error: the URL is printed either way.
fn open_browser(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let url = url.to_string();
    std::thread::spawn(move || {
        let _ = Command::new(opener)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

/// One dashboard request answered here without a server: what `furmi node call`
/// runs when a hub asks over SSH. Being able to log in is the authentication,
/// so there is no token, host or origin to check, which is also why it serves
/// only the `/api` routes and never forwards.
pub fn call(home: &Home, method: &str, url: &str, body: &str) -> Result<(u16, String)> {
    let method = match method {
        "GET" => Method::Get,
        "POST" => Method::Post,
        other => anyhow::bail!("`{other}` isn't GET or POST"),
    };
    let path = url.split('?').next().unwrap_or("");
    if !path.starts_with("/api/") || path.contains(['@', '%']) || events::kind_of(url).is_some() {
        anyhow::bail!("`{url}` isn't something a node answers");
    }
    let ctx = Ctx {
        home,
        token: String::new(),
        index: String::new(),
        cwd_repo: None,
        remote: false,
        gated: false,
        allowed_hosts: Vec::new(),
        peer: true,
        token_from: None,
    };
    let reply = route(&ctx, &method, url, body);
    Ok((reply.status, reply.body))
}

fn handle<'scope, 'env>(
    ctx: &'env Ctx<'env>,
    sessions: &Sessions,
    mut request: Request,
    scope: &'scope std::thread::Scope<'scope, 'env>,
) {
    let url = request.url().to_string();
    let header = |name: &'static str| {
        request
            .headers()
            .iter()
            .find(|h| h.field.equiv(name))
            .map(|h| h.value.as_str().to_string())
    };
    let accept = header("Accept");
    let host = header("Host");
    let origin = header("Origin");
    let token = header(TOKEN_HEADER);
    let authorization = header("Authorization");
    let cookie = header("Cookie");
    let https = forwarded_https(header("X-Forwarded-Proto").as_deref());
    let is_post = *request.method() == Method::Post;
    // A browser asks for HTML; a CLI, a proxy or the page's own fetch doesn't.
    // Only the former gets a page it can act on when refused — the rest keeps
    // the one-line plain text it can parse.
    let wants_page = !is_post && accept.as_deref().is_some_and(|a| a.contains("text/html")) && {
        let path = url.split('?').next().unwrap_or("");
        is_page(
            &path
                .split('/')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>(),
        )
    };

    // The refusal page's form posts the token here, so it never sits in an
    // address, the history or a proxy's log. A right one is traded for a
    // session exactly as `?token=` is.
    let page_path = {
        let path = url.split('?').next().unwrap_or("");
        is_page(
            &path
                .split('/')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>(),
        )
    };
    let host_ok = host.as_deref().is_some_and(|h| hosts_ok(ctx, h));
    let signing_in = is_post && ctx.gated && page_path && host_ok;
    // Whether the new session is to be remembered, and what to say if the
    // form didn't get one. A loopback dashboard remembers every session.
    let mut remember = false;
    let mut refused = Why::WrongToken;
    let signed_in = signing_in && {
        let mut form = String::new();
        let _ = request.as_reader().take(4096).read_to_string(&mut form);
        let asked = ctx.remote && form_field(&form, "remember").is_some();
        match form_field(&form, "pair") {
            // A device link: used up here, not when it is merely opened.
            Some(code) => match sessions.redeem(&code, Instant::now()) {
                Some(may_remember) => {
                    remember = asked && may_remember;
                    true
                }
                None => {
                    refused = Why::PairGone;
                    false
                }
            },
            None => {
                remember = asked;
                same_token(&form_field(&form, "token").unwrap_or_default(), &ctx.token)
            }
        }
    };

    let access = if signed_in {
        Access::Exchange
    } else if host.as_deref().is_some_and(|h| hosts_ok(ctx, h)) && !signing_in {
        authenticate(
            ctx,
            sessions,
            request.method(),
            &url,
            authorization.as_deref(),
            cookie.as_deref(),
            Instant::now(),
        )
    } else {
        Access::Denied
    };
    // What the browser's cookie jar gets out of this response.
    let mut set_cookies: Vec<String> = Vec::new();
    let mut location = None;
    let mut signed_out = false;
    // The token a POST must carry: the page's own, if it has a session.
    let page_token = match &access {
        Access::Session { page_token, .. } => Some(page_token.as_str()),
        _ => None,
    };
    let result = if !host.as_deref().is_some_and(|h| hosts_ok(ctx, h)) {
        if ctx.remote {
            if wants_page {
                reply(
                    403,
                    HTML,
                    recovery_page(ctx, &url, host_refusal(ctx, &host)),
                )
            } else {
                reply(403, "text/plain", "forbidden: not an allowed host")
            }
        } else {
            reply(403, "text/plain", "forbidden: not a loopback host")
        }
    } else if access == Access::Denied {
        if wants_page {
            // A cookie that named a session once is a different story from a
            // browser that never had one, and the dead one is thrown away so a
            // reload doesn't send it again.
            if had_session(cookie.as_deref()) {
                set_cookies.push(dead_session_cookie_expiry());
            }
            let why = match query_param(&url, "pair") {
                Some(code) => match sessions.invited(code, Instant::now()) {
                    Some(may_remember) => Why::Pair { code, may_remember },
                    None => Why::PairGone,
                },
                None if had_session(cookie.as_deref()) => Why::ExpiredSession,
                None => Why::NoSession,
            };
            reply(401, HTML, recovery_page(ctx, &url, why))
        } else if signing_in {
            reply(401, HTML, recovery_page(ctx, &url, refused))
        } else {
            reply(
                401,
                "text/plain",
                "unauthorized: missing or wrong bearer token",
            )
        }
    } else if access == Access::Exchange {
        // The token in the address is traded for a session cookie, and the
        // browser sent on to the same page without it, so it never stays in
        // the history or the bar.
        let opened = if remember {
            sessions.open_kept(Instant::now())
        } else {
            sessions.open(Instant::now())
        };
        match opened {
            Ok((id, _)) => {
                set_cookies.push(sessions.cookie(&id, https));
                location = Some(stripped_location(&url));
                reply(303, "text/plain", "")
            }
            Err(e) => reply(500, "text/plain", format!("{e:#}")),
        }
    } else if is_post
        && !(origin.as_deref().is_none_or(|o| origins_ok(ctx, o))
            && token.as_deref().is_some_and(|t| {
                same_token(t, &ctx.token) || page_token.is_some_and(|p| same_token(t, p))
            }))
    {
        reply(403, "text/plain", "forbidden: missing or wrong token")
    } else if is_post && url.split('?').next() == Some("/api/session/invite") {
        // "Add a device": a link that signs one more browser in, once.
        if !ctx.remote {
            json_reply(
                409,
                serde_json::json!({ "error":
                    "this dashboard only serves this machine, so no other device can reach it" })
                .to_string(),
            )
        } else {
            let (from, may_remember) = match &access {
                Access::Session { id, .. } => (Some(id.as_str()), sessions.is_kept(id)),
                // The master token itself, which can be remembered anyway.
                _ => (None, true),
            };
            let scheme = if https { "https" } else { "http" };
            let invite = sessions
                .invite(from, may_remember, Instant::now())
                .and_then(|code| {
                    let link = format!(
                        "{scheme}://{}/?pair={code}",
                        host.as_deref().unwrap_or_default()
                    );
                    let qr = qr_svg(&link)?;
                    Ok(serde_json::json!({
                        "url": link,
                        "qr": qr,
                        "minutes": INVITE_TTL.as_secs() / 60,
                        "may_remember": may_remember,
                    }))
                });
            match invite {
                Ok(v) => json_reply(200, v.to_string()),
                Err(e) => json_reply(
                    500,
                    serde_json::json!({ "error": format!("{e:#}") }).to_string(),
                ),
            }
        }
    } else if is_post && url.split('?').next() == Some("/api/session/end") {
        // "Sign out", or "sign out everywhere": the session (or all of them)
        // ends on the server, and this browser's cookie is thrown away.
        let mut body = String::new();
        let _ = request.as_reader().take(1024).read_to_string(&mut body);
        let everywhere =
            serde_json::from_str::<serde_json::Value>(&body).is_ok_and(|v| v["all"] == true);
        match &access {
            _ if everywhere => sessions.clear(Instant::now()),
            Access::Session { id, .. } => sessions.close(id, Instant::now()),
            _ => {}
        }
        signed_out = true;
        json_reply(200, "{\"ok\":true}".into())
    } else if let Some(kind) = (!is_post).then(|| events::kind_of(&url)).flatten() {
        // A stream holds its thread for as long as the page is open, so it
        // gets one of its own instead of a worker.
        match events::claim_slot() {
            Some(slot) => {
                scope.spawn(move || events::serve(ctx, request, slot, kind));
                return;
            }
            None => reply(503, "text/plain", "too many open streams"),
        }
    } else {
        let mut body = String::new();
        let mut too_big = request
            .body_length()
            .is_some_and(|n| n as u64 > MAX_BODY_BYTES);
        if is_post && !too_big {
            // One byte past the limit, so a body with no length is caught too.
            let _ = request
                .as_reader()
                .take(MAX_BODY_BYTES + 1)
                .read_to_string(&mut body);
            too_big = body.len() as u64 > MAX_BODY_BYTES;
        }
        if too_big {
            json_reply(
                413,
                serde_json::json!({ "error": format!(
                    "that is over {} KB, the most the dashboard takes in one form; \
                     for a longer prompt write the task file or pipe it to `furmi add`",
                    MAX_BODY_BYTES / 1024
                ) })
                .to_string(),
            )
        } else {
            route(ctx, request.method(), &url, &body)
        }
    };
    let mut result = result;
    // A browser that typed (or followed) an address the dashboard doesn't
    // have gets a page that leads back, not eleven bytes of plain text.
    if result.status == 404
        && !is_post
        && !url.starts_with("/api/")
        && accept.as_deref().is_some_and(|a| a.contains("text/html"))
    {
        result = reply(404, HTML, recovery::not_found());
    }
    let is_index = result.content_type.starts_with("text/html");
    let nonce = random_token().unwrap_or_default();
    if is_index {
        result.body = result.body.replace("__FURMI_NONCE__", &nonce);
    }
    if signed_out {
        set_cookies.push(dead_session_cookie_expiry());
    } else if let Access::Session { id, page_token } = &access {
        // Sliding: every answer re-arms the browser's copy of the cookie.
        set_cookies.push(sessions.cookie(id, https));
        if is_index {
            result.body = result.body.replace("__FURMI_TOKEN__", page_token);
        }
    } else if is_index && ctx.gated {
        // A bearer-authenticated page load: the master token it already has.
        result.body = result.body.replace("__FURMI_TOKEN__", &ctx.token);
    }
    let mut response = match result.asset {
        Some(bytes) => Response::from_data(bytes).with_status_code(result.status),
        None => Response::from_string(result.body).with_status_code(result.status),
    };
    let mut add = |name: &str, value: &str| {
        if let Ok(h) = Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            response.add_header(h);
        }
    };
    add("Content-Type", result.content_type);
    // The state behind the page is never cached; the logo is the one thing that
    // can be, and it only changes when the binary does.
    add(
        "Cache-Control",
        if result.asset.is_some() {
            "max-age=86400"
        } else {
            "no-store"
        },
    );
    add("X-Content-Type-Options", "nosniff");
    // Nothing the dashboard links to needs to know where the click came from.
    add("Referrer-Policy", "no-referrer");
    if is_index {
        add("X-Frame-Options", "DENY");
        // Only the page's own script runs: it carries this response's nonce,
        // so markup that slipped through as text can't bring a script along.
        add(
            "Content-Security-Policy",
            &format!(
                "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; \
                 img-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'self'; \
                 frame-ancestors 'none'"
            ),
        );
        // The 30-day cookie older versions set held the master token; it
        // is never read now, so tell the browser to drop it.
        if ctx.remote {
            set_cookies.push(legacy_cookie_expiry());
        }
    }
    for cookie in &set_cookies {
        add("Set-Cookie", cookie);
    }
    if let Some(location) = &location {
        add("Location", location);
    }
    let _ = request.respond(response);
}

#[cfg(test)]
mod call_tests {
    use super::*;

    fn home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::resolve(Some(dir.path().to_path_buf())).unwrap();
        for d in home.dirs() {
            std::fs::create_dir_all(d).unwrap();
        }
        (dir, home)
    }

    #[test]
    fn a_node_call_only_answers_api_routes_of_its_own() {
        let (_dir, home) = home();
        for url in [
            "/etc/passwd",
            "/",
            "/api/events",
            "/api/tasks/t/logs/stream",
            "/api/tasks/t%40box/cancel",
            "/api/tasks/t@box/cancel",
        ] {
            assert!(call(&home, "GET", url, "").is_err(), "{url}");
        }
        assert!(call(&home, "DELETE", "/api/state", "").is_err());
    }

    #[test]
    fn a_node_call_never_passes_a_request_on() {
        let (_dir, home) = home();
        // A node called `box` that, if consulted, would be unreachable (a 502).
        std::fs::write(
            home.root().join("nodes.toml"),
            "[[node]]\nname = \"box\"\nssh = \"-nonsense\"\n",
        )
        .unwrap();

        // Its own repos, not box's.
        let (status, _) = call(&home, "GET", "/api/repos?node=box", "").unwrap();
        assert_eq!(status, 200);
        // No merge: a hub asking a hub can't loop.
        let (_, state) = call(&home, "GET", "/api/state", "").unwrap();
        assert!(!state.contains("\"nodes\""), "{state}");
        // A form naming another machine, or `auto`, is this machine's own.
        for node in ["box", "auto"] {
            let form = format!(r#"{{"prompt":"p","scratch":true,"node":"{node}"}}"#);
            let (status, answer) = call(&home, "POST", "/api/tasks", &form).unwrap();
            assert!(
                status != 502 && status != 404 && status != 409,
                "{node}: {status} {answer}"
            );
        }
    }
}
