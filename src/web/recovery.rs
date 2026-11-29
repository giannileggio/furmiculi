//! What a browser is shown when the dashboard refuses it: a page that says
//! how to get back in, instead of one line of plain text nobody can act on.
//!
//! Only a page load that asked for HTML gets this; the CLI, a proxy or an
//! `/api` call still gets the plain-text refusal, which is what it can read.

use super::auth::REMEMBER_TTL;

/// Which refusal the page explains.
pub(super) enum Why<'a> {
    /// No session cookie on the request: a first visit, or a cleared jar.
    NoSession,
    /// A cookie that names no live session: it idled past its TTL, or the
    /// dashboard restarted, which drops every session it handed out.
    ExpiredSession,
    /// The form was sent with a token that isn't this dashboard's.
    WrongToken,
    /// A device link that still works, opened but not yet used.
    Pair { code: &'a str, may_remember: bool },
    /// A device link that was already used, or ran out.
    PairGone,
    /// The `Host` asked for is not on the allowlist, and the ones that are.
    Host {
        asked: &'a str,
        allowed: &'a [String],
    },
}

pub(super) struct Ask<'a> {
    pub(super) why: Why<'a>,
    /// The command that prints a sign-in link on the machine serving this,
    /// when the token is somewhere that command can read it.
    pub(super) open_cmd: Option<&'a str>,
    /// Where the form sends the pasted token: this same page, so a deep link
    /// survives the round trip (the token is traded for a cookie there).
    pub(super) action: &'a str,
    /// Where the token came from at startup (`~/.furmiculi/web-token`), when
    /// it was a file worth naming. Never the token itself.
    pub(super) token_from: Option<&'a str>,
    /// A loopback dashboard: the browser is on the machine itself, so the way
    /// in is `furmi open`, not a file to `cat` over SSH.
    pub(super) local: bool,
    /// How long the session being asked for lasts without a request.
    pub(super) ttl: std::time::Duration,
}

/// `<`, `>`, `&` and `"` out of anything that came off the wire or a flag.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// "Keep me signed in", for a dashboard whose sessions are otherwise short.
/// Never ticked for you.
fn remember_box() -> String {
    format!(
        r#"<label class="check"><input type="checkbox" name="remember" value="1">
    Keep this browser signed in (until {span} without a visit)</label>
  <p class="hint">Only on a device that is yours: whoever can use this browser can use the dashboard.</p>"#,
        span = idle_span(REMEMBER_TTL)
    )
}

/// The username is there for password managers, which save and fill a login
/// and not a lone password box. It isn't shown, and the server ignores it.
fn form(action: &str, local: bool) -> String {
    format!(
        r#"<form method="post" action="{action}">
  <input class="offscreen" type="text" name="username" value="furmi dashboard"
         autocomplete="username" readonly tabindex="-1" aria-hidden="true">
  <label for="token">Paste the dashboard token</label>
  <div class="row">
    <input id="token" name="token" type="password" autocomplete="current-password"
           spellcheck="false" required autofocus placeholder="the token">
    <button type="submit">Open</button>
  </div>
  {remember}
</form>"#,
        action = esc(action),
        remember = if local { String::new() } else { remember_box() }
    )
}

/// What a device link opens: one button. The link is only used up when it is
/// pressed, so a chat app that fetches a preview of it doesn't spend it.
fn pair_form(action: &str, code: &str, may_remember: bool) -> String {
    format!(
        r#"<form method="post" action="{action}">
  <input type="hidden" name="pair" value="{code}">
  <button type="submit">Sign in this device</button>
  {remember}
</form>"#,
        action = esc(action),
        code = esc(code),
        remember = if may_remember {
            remember_box()
        } else {
            String::new()
        }
    )
}

/// A command in a box with a button that copies it. The button starts hidden:
/// only the script shows it, so without one there's no button that does nothing.
fn command(cmd: &str) -> String {
    format!(
        r#"<div class="cmd"><pre><code>{cmd}</code></pre><button type="button" class="copy" aria-live="polite" hidden>Copy</button></div>"#,
        cmd = esc(cmd)
    )
}

/// `navigator.clipboard` only exists over HTTPS or on loopback, and a tailnet
/// dashboard is usually plain HTTP, so this selects the text and uses the older
/// copy command. If that fails too, the text is left selected to copy by hand.
const COPY_SCRIPT: &str = r#"<script nonce="__FURMI_NONCE__">
for (const button of document.querySelectorAll(".copy")) {
  button.hidden = false;
  button.addEventListener("click", () => {
    const selection = getSelection();
    selection.selectAllChildren(button.parentElement.querySelector("code"));
    const copied = document.execCommand("copy");
    if (copied) selection.removeAllRanges();
    button.textContent = copied ? "Copied" : "Selected: copy it";
    setTimeout(() => { button.textContent = "Copy"; }, 2000);
  });
}
</script>"#;

/// The "how do I get it" block: the one command, and the address with the
/// token in it, for whoever would rather use the bar than the box.
/// "15 minutes", "30 days": how long a session idles before it ends.
fn idle_span(ttl: std::time::Duration) -> String {
    let secs = ttl.as_secs();
    if secs >= 2 * 86_400 {
        format!("{} days", secs / 86_400)
    } else {
        format!("{} minutes", secs / 60)
    }
}

/// The same block for a dashboard on this machine: one command does it.
fn where_from_local(ask: &Ask) -> String {
    format!(
        r#"<section>
  <h2>The quick way in</h2>
  <p>In a terminal on this machine, run:</p>
  {cmd}
  <p class="hint">It opens this dashboard signed in (<code>furmi open --print</code> shows the
  link instead). The dashboard asks because any program on this machine can reach this
  address, and the page can queue work that runs as you. This browser then stays signed in
  for {span} without a visit. To serve without asking, set <code>trust_local = true</code>
  under <code>[web]</code> in config.toml.</p>
</section>"#,
        cmd = command("furmi open"),
        span = idle_span(ask.ttl)
    )
}

fn where_from(ask: &Ask) -> String {
    if ask.local {
        return where_from_local(ask);
    }
    let quick = match ask.open_cmd {
        Some(cmd) => format!(
            "<section>\n<h2>The quick way in</h2>\n\
             <p>On the machine serving this dashboard, run this and open the link it prints. \
             There is nothing to paste:</p>\n{}\n\
             <p class=\"hint\">From another computer, put <code>ssh your-box</code> in front. \
             The link holds the token, so don't share it.</p>\n</section>",
            command(cmd)
        ),
        None => String::new(),
    };
    let token = match ask.token_from {
        // `--token` put it on the command line, so there is no file to name.
        Some(from) if from.starts_with('-') => {
            "<p>The token was given to <code>furmi web</code> as a flag. Ask whoever \
             started the dashboard for it.</p>"
                .to_string()
        }
        Some(path) => format!(
            "<p>To paste it instead, it is in a file on that machine:</p>\n{}",
            command(&format!("cat {path}"))
        ),
        None => "<p>On the machine serving this dashboard, it is in the token file \
                <code>furmi web --token-file</code> was pointed at (by default \
                <code>~/.furmiculi/web-token</code>).</p>"
            .to_string(),
    };
    format!(
        r#"{quick}
<section>
  <h2>Where the token is</h2>
  {token}
</section>
<p class="hint">Already signed in on another device? Open <b>Setup</b> there and choose
<b>Add a device</b>. Otherwise a session lasts {span} without a request, unless you tick
the box above.</p>"#,
        span = idle_span(ask.ttl)
    )
}

fn host_section(asked: &str, allowed: &[String]) -> String {
    let names: String = allowed
        .iter()
        .map(|h| format!("<li><code>{}</code></li>", esc(h)))
        .collect();
    format!(
        r#"<p>This browser asked for <code>{asked}</code>, which is not a name this
dashboard answers to.</p>
<section>
  <h2>Names it does answer to</h2>
  <ul class="hosts">{names}</ul>
  <p class="hint">Use one of those in the address bar. The names come from
  <code>--allowed-host</code>, or from <code>[web] allowed_hosts</code> in config.toml.</p>
</section>"#,
        asked = esc(asked)
    )
}

/// What a browser gets at an address the dashboard doesn't have.
pub(super) fn not_found() -> String {
    r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Furmiculi — Not found</title>
<link rel="icon" type="image/png" href="/logo.png">
<style>
  :root { --bg: #f2f2f3; --text: #1d1f20; --muted: #5d5d60; --accent: #416180; }
  @media (prefers-color-scheme: dark) {
    :root { --bg: #141617; --text: #e6e7e9; --muted: #a9a9ac; --accent: #9dc0e3; }
  }
  body { margin: 0; padding: 80px 20px; background: var(--bg); color: var(--text); text-align: center;
    font: 15px/1.55 -apple-system, BlinkMacSystemFont, "Segoe UI", Helvetica, Arial, sans-serif; }
  h1 { font-size: 22px; font-weight: 600; margin: 0 0 8px; }
  p { color: var(--muted); margin: 0 0 20px; }
  a { color: var(--accent); font-weight: 600; }
</style>
</head>
<body>
<h1>There's nothing at this address</h1>
<p>The link may be mistyped, or from an older furmiculi.</p>
<a href="/">Back to the dashboard</a>
</body>
</html>
"#
    .to_string()
}

/// The whole page, styled like the dashboard: same palette, same system font,
/// It works with no script (the form is a plain POST); the one it carries only
/// runs the copy buttons.
pub(super) fn page(ask: &Ask) -> String {
    let (title, lead) = match &ask.why {
        Why::NoSession if ask.local => (
            "Sign in",
            "This browser hasn't been signed in to the dashboard yet.",
        ),
        Why::ExpiredSession if ask.local => (
            "Signed out",
            "This browser's session has ended. Sign in again to carry on.",
        ),
        Why::NoSession => (
            "Token needed",
            "This dashboard serves other machines, so every visit has to carry its \
             token. Paste it once and this browser keeps a cookie.",
        ),
        Why::ExpiredSession => (
            "Session expired",
            "The session this browser had has run out. Restarting the dashboard drops \
             every session too. Paste the token again to carry on.",
        ),
        Why::WrongToken => (
            "That token isn't right",
            "It doesn't match this dashboard's token. Check for a missing character or a \
             stray space, and try again.",
        ),
        Why::Pair { .. } => (
            "Add this device",
            "A browser that is already signed in made this link. It works once.",
        ),
        Why::PairGone => (
            "That link no longer works",
            "A device link works once and only for a few minutes. Make a new one in Setup, \
             or paste the token.",
        ),
        Why::Host { .. } => ("Not a name this dashboard answers to", ""),
    };
    let (extra, form, where_from) = match &ask.why {
        Why::Host { asked, allowed } => {
            (host_section(asked, allowed), String::new(), String::new())
        }
        // Nothing about the token: this device doesn't need it.
        Why::Pair { code, may_remember } => (
            String::new(),
            pair_form(ask.action, code, *may_remember),
            String::new(),
        ),
        _ => (String::new(), form(ask.action, ask.local), where_from(ask)),
    };
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Furmiculi — {title}</title>
<link rel="icon" type="image/png" href="/logo.png" media="(prefers-color-scheme: light)">
<link rel="icon" type="image/png" href="/logo-dark.png" media="(prefers-color-scheme: dark)">
<style>
  :root {{
    --bg: #f2f2f3; --surface: #e9e9ea; --border: rgba(29,31,32,.16);
    --text: #1d1f20; --muted: #5d5d60; --accent: #5980a6; --accent-wash: #d6ebff;
    --warn: #9a5b00;
  }}
  @media (prefers-color-scheme: dark) {{
    :root {{
      --bg: #141617; --surface: #1c1f21; --border: rgba(230,231,233,.16);
      --text: #e6e7e9; --muted: #a9a9ac; --accent: #7fa6cc; --accent-wash: #2c455d;
      --warn: #e0a85a;
    }}
  }}
  * {{ box-sizing: border-box; }}
  body {{
    margin: 0; padding: 40px 20px; background: var(--bg); color: var(--text);
    font: 14px/1.55 -apple-system, BlinkMacSystemFont, "Segoe UI", Helvetica, Arial, sans-serif;
  }}
  main {{ max-width: 620px; margin: 0 auto; }}
  h1 {{ font-size: 20px; font-weight: 600; letter-spacing: -.01em; margin: 0 0 18px; }}
  h1 span {{ color: var(--muted); font-weight: 400; }}
  h2 {{ font-size: 13px; text-transform: uppercase; letter-spacing: .06em;
        color: var(--muted); margin: 0 0 8px; }}
  p {{ margin: 0 0 12px; }}
  .lead {{ font-size: 15px; }}
  code, pre {{ font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 13px; }}
  pre {{ margin: 0 0 12px; padding: 10px 12px; overflow-x: auto;
         background: var(--surface); border: 1px solid var(--border); border-radius: 8px; }}
  pre code {{ font-size: 12.5px; }}
  form {{ margin: 22px 0; }}
  label {{ display: block; font-weight: 600; margin-bottom: 6px; }}
  .row {{ display: flex; gap: 8px; }}
  .offscreen {{ position: absolute; left: -9999px; width: 1px; height: 1px; }}
  label.check {{ display: flex; gap: 8px; align-items: baseline; font-weight: 400; margin: 12px 0 2px; }}
  .row input {{
    flex: 1; min-width: 0; padding: 9px 11px; border-radius: 8px;
    border: 1px solid var(--border); background: var(--surface); color: var(--text);
    font: inherit;
  }}
  input:focus {{ outline: 2px solid var(--accent); outline-offset: 1px; }}
  button {{
    padding: 9px 18px; border-radius: 8px; border: 1px solid transparent;
    background: var(--accent); color: #fff; font: inherit; font-weight: 600; cursor: pointer;
  }}
  button:hover {{ filter: brightness(1.08); }}
  section {{ margin-top: 26px; padding-top: 18px; border-top: 1px solid var(--border); }}
  .cmd {{ display: flex; gap: 8px; align-items: stretch; margin-bottom: 12px; }}
  .cmd pre {{ flex: 1; min-width: 0; margin: 0; }}
  ul.hosts {{ margin: 0 0 12px; padding-left: 20px; }}
  ul.hosts li {{ margin-bottom: 4px; }}
  .hint {{ color: var(--muted); font-size: 13px; }}
</style>
</head>
<body>
<main>
<h1>Furmiculi <span>· {title}</span></h1>
{extra}
<p class="lead">{lead}</p>
{form}
{where_from}
</main>
{script}
</body>
</html>
"#,
        title = esc(title),
        lead = esc(lead),
        extra = extra,
        form = form,
        where_from = where_from,
        script = COPY_SCRIPT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask<'a>(why: Why<'a>, action: &'a str, token_from: Option<&'a str>) -> Ask<'a> {
        Ask {
            why,
            open_cmd: Some("furmi open --print"),
            action,
            token_from,
            local: false,
            ttl: std::time::Duration::from_secs(15 * 60),
        }
    }

    #[test]
    fn a_first_refusal_offers_the_box_the_command_and_the_link() {
        let page = page(&ask(Why::NoSession, "/", Some("~/.furmiculi/web-token")));
        assert!(
            page.contains("<form method=\"post\" action=\"/\">"),
            "{page}"
        );
        assert!(page.contains("cat ~/.furmiculi/web-token"), "{page}");
        assert!(page.contains(">furmi open --print<"), "{page}");
        assert!(page.contains("name=\"remember\""), "{page}");
        assert!(!page.contains("name=\"remember\" checked"), "{page}");
        assert!(page.contains("autocomplete=\"current-password\""), "{page}");
        assert!(page.contains("Token needed"), "{page}");
        // 15 minutes, said once, from the same constant the cookie uses.
        assert!(page.contains("15 minutes"), "{page}");
    }

    #[test]
    fn an_expired_session_says_so_and_a_flag_token_naming_no_file_still_helps() {
        let page = page(&Ask {
            open_cmd: None,
            ..ask(Why::ExpiredSession, "/tasks/w1", Some("--token"))
        });
        assert!(!page.contains("The quick way in"), "{page}");
        assert!(page.contains("Session expired"), "{page}");
        assert!(page.contains("action=\"/tasks/w1\""), "{page}");
        // No file to print, no `cat` of a made-up path.
        assert!(!page.contains("cat "), "{page}");
        assert!(page.contains("as a flag"), "{page}");
    }

    #[test]
    fn a_wrong_host_lists_the_ones_that_answer_and_offers_no_form() {
        let allowed = vec![
            "toolnet.example".to_string(),
            "tools.example:7433".to_string(),
        ];
        let page = page(&Ask {
            why: Why::Host {
                asked: "evil.example",
                allowed: &allowed,
            },
            open_cmd: None,
            action: "/",
            token_from: None,
            local: false,
            ttl: std::time::Duration::from_secs(900),
        });
        assert!(page.contains("<code>evil.example</code>"), "{page}");
        assert!(page.contains("<code>toolnet.example</code>"), "{page}");
        assert!(page.contains("<code>tools.example:7433</code>"), "{page}");
        assert!(!page.contains("<form"), "{page}");
        assert!(!page.contains("Where the token is"), "{page}");
    }

    #[test]
    fn a_device_link_is_one_button_and_offers_to_remember_only_when_allowed() {
        let render = |may_remember| {
            let why = Why::Pair {
                code: "c0de",
                may_remember,
            };
            page(&ask(why, "/", Some("~/.furmiculi/web-token")))
        };
        let short = render(false);
        assert!(short.contains("name=\"pair\" value=\"c0de\""), "{short}");
        assert!(!short.contains("name=\"remember\""), "{short}");
        assert!(!short.contains("web-token"), "{short}");
        assert!(render(true).contains("name=\"remember\""));
    }

    #[test]
    fn nothing_off_the_wire_reaches_the_page_unescaped() {
        let allowed = vec!["<script>alert(1)</script>".to_string()];
        let page = page(&Ask {
            why: Why::Host {
                asked: "\"><img src=x onerror=alert(1)>",
                allowed: &allowed,
            },
            open_cmd: None,
            action: "/\"><script>",
            token_from: Some("~/\"><script>"),
            local: false,
            ttl: std::time::Duration::from_secs(900),
        });
        assert!(!page.contains("<script>"), "{page}");
        assert!(!page.contains("<img src=x"), "{page}");
        assert!(page.contains("&lt;script&gt;"), "{page}");
    }

    #[test]
    fn the_page_is_html_and_its_one_script_carries_the_nonce() {
        let page = page(&ask(Why::NoSession, "/", Some("~/.furmiculi/web-token")));
        assert!(page.starts_with("<!doctype html>"), "{page}");
        assert_eq!(page.matches("<script").count(), 1, "{page}");
        assert!(
            page.contains("<script nonce=\"__FURMI_NONCE__\">"),
            "{page}"
        );
        assert!(page.contains("class=\"copy\""), "{page}");
        // Everything interpolated is closed, so the CSP can stay strict.
        assert!(page.ends_with("</html>\n"), "{page}");
    }
}
