//! The OAuth sign-in + consent page (plain HTML, no script).

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};

use crate::scope::{Scope, Scopes};

/// No script, no remote anything, never framed.
const CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; script-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'";

pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

const STYLE: &str = r#"
:root { color-scheme: light dark; --bg:#f6f4f1; --card:#fff; --fg:#1d1b19; --muted:#6b655e; --accent:#8a4fff; --err:#b3261e; --line:#e4dfd8; }
@media (prefers-color-scheme: dark) { :root { --bg:#151312; --card:#1f1c1a; --fg:#f1ece6; --muted:#a59d94; --accent:#b48cff; --err:#ff8a80; --line:#3a3532; } }
* { box-sizing: border-box; }
body { margin:0; background:var(--bg); color:var(--fg); font:16px/1.5 -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; }
main { max-width:420px; margin:6vh auto; padding:0 16px; }
.card { background:var(--card); border:1px solid var(--line); border-radius:16px; padding:24px; }
h1 { font-size:1.35rem; margin:0 0 6px; letter-spacing:-0.02em; }
p.sub { color:var(--muted); margin:0 0 8px; font-size:.95rem; }
label { display:block; font-size:.9rem; margin:14px 0 4px; }
input[type=email], input[type=password] { width:100%; padding:10px 12px; border-radius:10px; border:1px solid var(--line); background:transparent; color:var(--fg); font-size:1rem; }
fieldset { border:1px solid var(--line); border-radius:12px; margin:18px 0 0; padding:10px 14px; }
legend { font-size:.85rem; color:var(--muted); padding:0 4px; }
.scope { display:flex; gap:10px; align-items:flex-start; margin:8px 0; font-size:.92rem; }
.scope b { display:block; }
/* Allow leads in the DOM so Enter submits it; row-reverse restores Deny on the left. */
.row { display:flex; flex-direction:row-reverse; gap:10px; margin-top:22px; }
button { flex:1; padding:11px; border-radius:10px; border:1px solid var(--line); background:transparent; color:var(--fg); font-size:1rem; cursor:pointer; }
button.primary { background:var(--accent); border-color:var(--accent); color:#fff; font-weight:600; }
.err { color:var(--err); margin:12px 0 0; font-size:.95rem; }
.qr { text-align:center; margin:16px 0 0; }
.qr img { width:200px; height:200px; border-radius:10px; background:#fff; padding:6px; }
.qr p { margin:8px 0 0; }
.qr .short { font:600 1.25rem/1.2 ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; letter-spacing:.18em; color:var(--fg); }
.qr button { flex:none; margin-top:8px; padding:6px 14px; font-size:.9rem; }
.or { display:flex; align-items:center; gap:12px; margin:18px 0 4px; color:var(--muted); font-size:.8rem; letter-spacing:.08em; text-transform:uppercase; }
.or::before, .or::after { content:""; flex:1; height:1px; background:var(--line); }
#qr[hidden] + .or { display:none; }
.note { color:var(--muted); font-size:.8rem; margin-top:16px; }
.foot { margin-top:20px; }
code { font-size:.85em; word-break:break-all; }
@media (min-width: 860px) {
  main { max-width:920px; margin:8vh auto; padding:0 24px; }
  .card { display:grid; grid-template-columns:1fr 1fr; grid-template-areas:"intro qr" "scopes qr" "scopes or" "scopes creds" "scopes actions" "err err" "foot foot"; column-gap:48px; row-gap:4px; align-items:start; padding:36px 40px 28px; }
  .card::before { content:""; grid-column:2; grid-row:1 / 6; border-left:1px solid var(--line); margin-left:-24px; pointer-events:none; }
  form { display:contents; }
  .intro { grid-area:intro; }
  p.sub { margin-bottom:12px; }
  .qr { grid-area:qr; margin:0; }
  .or { grid-area:or; margin:12px 0 4px; }
  .creds { grid-area:creds; }
  fieldset { grid-area:scopes; margin:8px 0 0; }
  .err { grid-area:err; margin-top:16px; }
  .row { grid-area:actions; margin-top:18px; }
  .foot { grid-area:foot; }
}
@media (min-width: 860px) and (max-height: 800px) {
  main { margin: 2vh auto; }
  .card { padding: 22px 32px 16px; row-gap: 0; }
  .qr img { width: 160px; height: 160px; }
  .qr .short { font-size: 1.15rem; margin-top: 6px; }
  .or { margin: 8px 0 0; }
  p.sub { margin-bottom: 6px; }
  fieldset { margin-top: 4px; }
  .row { margin-top: 12px; }
  .foot { margin-top: 12px; }
}
"#;

fn page(title: &str, body: &str, status: StatusCode) -> Response {
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><meta name=\"referrer\" content=\"no-referrer\"><title>{}</title><style>{STYLE}</style></head><body><main>{body}</main></body></html>",
        esc(title)
    );
    let mut r = (status, Html(html)).into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

pub fn error_page(msg: &str) -> Response {
    page(
        "Lucina sign-in",
        &format!(
            "<div class=\"card\"><h1>Can't continue</h1><p class=\"err\">{}</p><p class=\"note\">Close this window and start the connection again from your app.</p></div>",
            esc(msg)
        ),
        StatusCode::BAD_REQUEST,
    )
}

/// Sign-in + consent form. `request_id` points at the validated request
/// kept server-side, so nothing security-relevant travels in hidden fields.
pub fn consent_page(
    request_id: &str,
    client_name: &str,
    redirect_uri: &str,
    scopes: &Scopes,
    error: Option<&str>,
) -> Response {
    let host = reqwest::Url::parse(redirect_uri)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default();
    let mut boxes = String::new();
    for s in Scope::ALL {
        if !scopes.contains(s) {
            continue;
        }
        boxes.push_str(&format!(
            "<label class=\"scope\"><input type=\"checkbox\" name=\"scope_{name}\" value=\"1\"{checked}><span><b>{name}</b>{desc}</span></label>",
            name = s.as_str(),
            checked = if s.explicit_only() { "" } else { " checked" },
            desc = esc(s.describe())
        ));
    }
    let err = error
        .map(|e| format!("<p class=\"err\" role=\"alert\">{}</p>", esc(e)))
        .unwrap_or_default();
    let body = format!(
        r#"<div class="card">
<div class="intro">
<h1>Connect {client} to Lucina</h1>
<p class="sub">Sign in with your Secretary account to let <b>{client}</b> ({host}) use Lucina. Only continue if you just started this connection yourself, in your own account.</p>
</div>
<div class="qr" id="qr" data-rid="{rid}" hidden>
<img id="qr-img" alt="QR code to approve this connection in the Secretary app" width="200" height="200">
<p class="short" id="qr-short" hidden></p>
<p class="note" id="qr-msg">Scan with the Secretary app (Account, Scan QR code) to approve without a password.</p>
<button type="button" id="qr-new" hidden>New QR code</button>
</div>
<div class="or" aria-hidden="true">or</div>
<form method="post" action="/oauth/authorize" autocomplete="on">
<input type="hidden" name="request_id" value="{rid}">
<div class="creds">
<label for="email">Email</label>
<input id="email" name="email" type="email" autocomplete="username" required>
<label for="password">Password</label>
<input id="password" name="password" type="password" autocomplete="current-password" required>
</div>
<fieldset><legend>Allow</legend>{boxes}</fieldset>
{err}
<div class="row"><button class="primary" type="submit" name="decision" value="approve">Allow</button><button type="submit" name="decision" value="deny" formnovalidate>Deny</button></div>
</form>
<p class="note foot">This connection has no tools that buy things, message other people or delete data; requests like that go to Lucina and her own confirmation flow. Revoke it any time with <code>secretary-mcp oauth revoke</code>.</p>
<script src="/oauth/authorize/qr.js" defer></script>
</div>"#,
        client = esc(client_name),
        host = esc(&host),
        rid = esc(request_id),
    );
    page(
        "Connect to Lucina",
        &body,
        if error.is_some() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::OK
        },
    )
}

/// The page's QR script (served from our own origin, so the CSP stays free of `unsafe-inline`).
pub fn qr_script() -> Response {
    let mut r = (StatusCode::OK, QR_JS).into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

const QR_JS: &str = r#"(function () {
  var box = document.getElementById('qr');
  if (!box) return;
  var rid = box.getAttribute('data-rid');
  var img = document.getElementById('qr-img');
  var msg = document.getElementById('qr-msg');
  var again = document.getElementById('qr-new');
  var form = document.querySelector('form[action="/oauth/authorize"]');
  var shortEl = document.getElementById('qr-short');
  var renewals = 0, timer = null, busy = false, done = false;
  function body() {
    var p = 'request_id=' + encodeURIComponent(rid);
    var boxes = form.querySelectorAll('input[type=checkbox]');
    for (var i = 0; i < boxes.length; i++) {
      if (boxes[i].checked) p += '&' + encodeURIComponent(boxes[i].name) + '=1';
    }
    return p;
  }
  function post(path) {
    return fetch(path, {
      method: 'POST', credentials: 'same-origin', cache: 'no-store',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded' }, body: body()
    }).then(function (r) { return r.json(); });
  }
  function stop() { if (timer) { clearInterval(timer); timer = null; } }
  function expired() {
    stop(); box.hidden = false; if (shortEl) shortEl.hidden = true;
    if (renewals >= 5) { msg.textContent = 'This QR code expired.'; again.hidden = false; return; }
    renewals++; start();
  }
  function start() {
    stop(); again.hidden = true;
    post('/oauth/authorize/qr').then(function (j) {
      if (!j || !j.image) { box.hidden = true; return; }
      img.src = j.image; box.hidden = false;
      if (shortEl) { shortEl.textContent = j.shortCode || ''; shortEl.hidden = !j.shortCode; }
      msg.textContent = 'Scan with the Secretary app (Account, Scan QR code) to approve without a password.';
      timer = setInterval(poll, 2000);
    }).catch(function () { box.hidden = true; });
  }
  function poll() {
    if (busy || done) return;
    busy = true;
    post('/oauth/authorize/qr/poll').then(function (j) {
      busy = false;
      if (!j) return;
      if (j.status === 'approved' || j.status === 'denied') {
        done = true; stop(); msg.textContent = 'Approved, continuing...';
        window.location.href = j.redirect;
      } else if (j.status === 'expired') { expired(); }
      else if (j.status === 'scopes') { msg.textContent = 'Pick at least one permission, then approve in the app.'; }
      else if (j.status === 'gone') { done = true; stop(); msg.textContent = 'This sign-in request expired. Start again from your app.'; }
    }).catch(function () { busy = false; });
  }
  again.addEventListener('click', function () { renewals = 0; msg.textContent = ''; start(); });
  start();
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[test]
    fn escapes() {
        assert_eq!(
            esc("<a href=\"x\">'&"),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;"
        );
    }

    async fn consent_html() -> String {
        let res = consent_page(
            "rid-1",
            "Some Client",
            "https://client.example/callback",
            &Scopes::default_grant(),
            None,
        );
        let bytes = to_bytes(res.into_body(), 1 << 20).await.expect("body");
        String::from_utf8(bytes.to_vec()).expect("utf-8")
    }

    /// Enter in a text field is implicit submission, and that fires the first
    /// submit button in DOM order: it has to be Allow, not Deny.
    #[tokio::test]
    async fn enter_defaults_to_allow() {
        let html = consent_html().await;
        let tag = "<form method=\"post\" action=\"/oauth/authorize\"";
        let at = html.find(tag).expect("the consent form") + tag.len();
        let form = html[at..html.find("</form>").expect("form end")].to_owned();

        let approve = form
            .find(r#"<button class="primary" type="submit" name="decision" value="approve">Allow</button>"#)
            .expect("an approve submit button");
        let deny = form
            .find(r#"<button type="submit" name="decision" value="deny" formnovalidate>Deny</button>"#)
            .expect("a deny submit button");
        assert!(
            approve < deny,
            "Deny must not be the form's first submit button, Enter would submit it: {form}"
        );
        assert_eq!(form.matches(r#"type="submit""#).count(), 2, "{form}");
        assert!(
            form.contains(
                r#"<input id="email" name="email" type="email" autocomplete="username" required>"#
            ),
            "Allow validates, so the form must still mark its fields required"
        );
        assert!(
            form.contains(r#"<input id="password" name="password" type="password" autocomplete="current-password" required>"#),
            "Allow validates, so the form must still mark its fields required"
        );
    }

    /// The swap is invisible: Deny keeps its place on the left.
    #[test]
    fn deny_stays_on_the_left() {
        let row = STYLE
            .split(".row {")
            .nth(1)
            .expect("the .row rule")
            .split('}')
            .next()
            .unwrap();
        assert!(row.contains("display:flex"), "{row}");
        assert!(row.contains("flex-direction:row-reverse"), "{row}");
    }
}
