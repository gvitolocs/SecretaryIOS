# Lucina puts a secret where it is needed (`secret_deliver`)

SD-R001 / SD-C001, slice A (server side). Owner, 2026-11-30: "make her lucina fully indiepnde handling secret with some
rust tools"; "fully indpeente yes, no need to ask permisison on phoen if im tolking through her mcp that is
authenticated". 2026-12-01: "has a counter mesasure lucina can check if its acutally me check if the mac is on the
tailscale"; "also count juno and iphone as my daily devices".

A caller (Grok Bot, Claude, any chat) says "put the Vodafone Salerno L2TP shared secret into that VPN entry on my Mac".
Lucina fetches the value from Infisical through the broker, delivers it to that target, checks it landed, and answers
"done" with the secret NAME and the target only. Callers pass names and targets, never values. No model is involved in
the copy-and-paste step.

Code: `crates/lucina-server/src/secret_deliver/` (`config`, `decide`, `tailnet`, `receiver`, `mod`), route
`POST /api/secretary/secrets/deliver` (api.rs), tools `secret_deliver` and `secret_targets`
(`crates/lucina-tools/src/tools/secret_deliver.rs`), example config `deploy/lucina-rs/secret-deliver.example.toml`.
The Mac side (receiver and root helper) is another slice; the wire contract is below.

## The flow

```
caller -> POST /secrets/deliver {name, project?, environment?, path?, target, caller{kind,name,id,capabilities}}
 1. target must be on the owner's list; the name must be one of THAT target's allowed refs (resolve_ref; ambiguous: refused)
 2. approval: mcp + capability `secrets` + config "mcp+secrets = false": none. Everyone else: the owner's one-use card
 3. presence gate (server decides): one of mac / iphone / juno online in `tailscale status --json` AND proving itself now
 4. target precondition: the Mac receiver says console == unlocked
 5. broker op exec with the dedicated token: the value arrives in a SecretValue, registered with the redactor
 6. ssh to the Mac receiver; the value goes on the child's stdin only, base64 in the deliver line
 7. receiver replies verified; `check` confirms the keychain item exists (for kind `macos_vpn_shared_secret` the
    receiver answers `verified: false`: see "The real VPN item cannot be read back" below)
 8. reply {status, secret_name, target, reason?, card_id?, verified?}; one timeline entry for the attempt, whatever it was
```

Order matters: nothing is read from the broker until the card (if any), the presence gate and the Mac's console state have
passed. A refusal before step 5 means the value was never fetched.

Steps 3 to 7 run under one deadline of 90 s, so the reply reaches secretary-server before its 120 s chat timeout (the card
wait, at most 20 s, comes before). Hit before the deliver started: refused "it took too long; nothing was sent to your
Mac". Hit during or after the deliver: refused "the Mac did not answer in time; it may or may not have the new secret",
and the timeline says so.

## The card

Reused: `lucina_approvals::Approvals`, the same mechanism as `secret.reveal` (the owner answers on his main device with
Face ID; the grant is an Ed25519 token verified against a pinned key and spent once). Action `secret.deliver`; the card
names the secret, the target and the caller; `ttlSecs` 600 (10 minutes); the payload hash covers action, ref, target and
caller (kind, name, id), so a card for request X cannot approve request Y; a grant is spent when used (replay refused), an
expired or denied card refuses. If he has not answered within 20 seconds the reply is `pending_card` with the card id;
asking again after he approves finds the same card and goes ahead. Approvals not configured: card callers are refused
(fail closed); the `mcp+secrets` path does not need them.

`needs a card` is a per-caller-kind setting: default true, and only `mcp+secrets` may be set to false (anything else in
`[cards]` is a config error). The shipped example sets exactly that.

## The presence gate (owner's counter-measure)

Decided by the server, never by the caller. Devices are pinned by Tailscale stable node ID. Observation:
`tailscale status --json`, each pinned ID found in `.Peer[]`, `Online == true`, first IPv4 of `TailscaleIPs`. Proof: for the
Mac the receiver `hello` over ssh with the pinned host key; for iPhone and Juno `tailscale ping -c 1 --timeout 3s <ip>`
exits 0 with a `pong from` line (WireGuard node-key proof). Any one device online and proven passes; a device online but
failing its proof does not count; the device that passed is recorded. The Mac target has its own precondition on top: the
Mac must be on the tailnet and its receiver must say `unlocked` (`locked`: "your Mac is locked"; `no_user`: "nobody is
logged in on your Mac").

What the presence gate does NOT prove: that he typed the request. It proves one of his devices is on his tailnet and
answering right now, not that he is looking at it.

## Trust boundary

- Targets, devices, allowed refs and the per-caller card setting come only from the owner-written config file
  (`LUCINA_SECRET_DELIVER_CONFIG`, default `<data_dir>/secret-deliver.toml`), read at start. No tool or route writes it,
  and a request body holding anything beyond names and a target (a `value` field, say) is refused.
- Readable target kinds (`clipboard`, `file`, `env_file`, anything unknown) cannot be listed: the config is refused at load,
  and the feature stays off. A target without allowed refs, an unknown device, a device with no receiver, an empty
  `sealed_reason`: refused.
- **The body is only a claim.** `/api/secretary/*` on lucina-rs has ONE shared bearer token (the Secretary service
  token), and several of Lucina's own services hold it (agentd, memo, media, proactive, diagnostics, ...). Any of them,
  or anything that steals the token from one of them, could write `{kind: "mcp", capabilities: ["secrets"]}` in a body.
  So `caller.kind` and `caller.capabilities` in the body decide nothing. The no-card path rests on a **delivery
  assertion** signed by secretary-server (p1), which is the one place that knows an MCP login was authenticated and what
  capabilities it holds:
  - the format and the verify function are the tiny crate `crates/lucina-assertion`, used by both sides (fixed vector in
    its tests): canonical JSON (keys sorted) of `{aud: "lucina-rs/secret-deliver", v: 1, caller_name, caller_id,
    capabilities, name, target, project|null, environment|null, path|null, nonce (32 hex), iat, exp}` plus `sig`, the
    Ed25519 signature (base64) over those exact bytes. `exp - iat` is at most 120 s, clock skew 30 s either way.
  - the key is secretary-server's own for this purpose, NOT the owner-grant key the broker trusts, so a leak of one does
    not give the other. lucina-rs pins the public key in `secret-deliver.toml`: `[mcp] assertion_public_key`.
  - lucina-rs checks signature, audience, version and time, that name, target, project, environment and path equal the
    request's (an assertion for another request is worthless), and that the nonce was not used before (kept in memory
    until the assertion could no longer verify). A restart inside those two minutes forgets the nonces, so one assertion
    could then be used once more; accepted, since it still only reaches the listed targets. The verify, the field check
    and the nonce check run under one lock with one `now` that never goes below the largest one used before (a floor),
    so neither two calls racing nor a clock stepping back can evict a nonce and let its assertion through again (SDV-04).
    The time checks use checked arithmetic: a sum or difference outside i64 is a refusal, never a wrap (SDV-05).
  - only a VALID assertion carrying `secrets` makes the caller `mcp+secrets` (no card). A valid assertion without
    `secrets` is an MCP caller that needs a card. A body with no assertion is a `service` caller (or `chat`, `telegram`,
    `web` as named) with no capabilities: a card. A body that says `kind: "mcp"`, or that carries an assertion, but whose
    assertion is missing, wrong, expired, replayed or for other fields is refused with "the request could not be
    verified", and the refusal is a line in the owner's timeline (shown as "unverified (claimed ...)").
  - an assertion is single use, so a `pending_card` retry of an MCP caller without `secrets` needs a new assertion.
  - without the key in the config nothing can be verified: MCP callers are refused, everyone else needs a card.
  - slice C (p1) signs one assertion per request with the real session's capabilities, and forwards it as the request's
    `assertion` field. Lucina's own chat tool sets `{kind: "chat", name: "lucina", capabilities: []}` itself, and no
    assertion.
- The broker token is a dedicated caller, `svc-lucina-deliver` (class services, `bind_unit` lucina-rs.service, exec grant on
  exactly the listed refs), read from `LUCINA_SECRET_DELIVER_TOKEN_FILE`. The broker logs the read (op exec, caller, ref).
- Broker error text is never echoed: only fixed plain reasons ("Lucina has no access to that secret", "the secret store is
  unreachable").

## Where the value exists, and for how long

| place | how long |
|---|---|
| broker reply line (read from the unix socket) | until the parse. `broker_call` reads the socket straight into one `Zeroizing<Vec<u8>>` of the line limit (1 MiB), with no `BufReader` and no regrow, and wipes it right after the parse |
| the parsed reply (`serde_json::Value`) | until the value is moved out; the rest of the reply's strings are wiped then |
| `serde_json`'s parse scratch | NOT wiped: while parsing a string with escapes, `serde_json` copies it into an internal scratch `Vec` that is freed without wiping (a plain value with no escapes is not copied there) |
| the redactor's copies (`lucina_secrets::redactor().register`) | NOT wiped, for the life of the process: the redactor keeps the value and its encodings (`encodings()`: the value JSON-escaped once and twice, URL-encoded, base64 at three alignments) and the matcher built from them, to mask them in any later output |
| `lucina_secrets::SecretValue` in `Deliverer::fetch` / `go` | from the read to the end of `go` (or until the 90 s deadline drops it); zeroized on drop. Registered with the redactor on read |
| deliver line (`Zeroizing<Vec<u8>>`, base64 inside the JSON line) | built in one allocation, wiped after the write to ssh stdin |
| ssh child's stdin pipe | until the child reads it |
| the Mac (receiver, helper stdin, keychain item) | the Mac slice; the keychain item is the destination |

It is never in: a prompt or reply, a tool argument or result, an HTTP reply, the timeline, a log, an ops record, an error
text, argv, or a child's environment (ssh runs with an empty environment). The canary self-test in
`secret_deliver/flow_tests.rs` checks replies, errors, timeline, captured tracing, ssh argv and ssh environment on success,
refusal, card expiry, broker failure, receiver failure and a locked Mac, and a second test plants a canary in each sink to
prove the check fails when it should. Limits: besides the two NOT-wiped rows above, the kernel
socket buffers and the Mac side are outside this process; `SecretValue` uses `secrecy`.

## Protocol v1 (server to Mac receiver, fixed by the lead)

SSH only: `ssh -F /dev/null -T -o BatchMode=yes -o IdentitiesOnly=yes -i <deliver_key> -o StrictHostKeyChecking=yes -o
UserKnownHostsFile=<pinned_known_hosts> -o HostKeyAlias=<receiver_id> -o ConnectTimeout=8 <user>@<ip>`, no remote
command; `<ip>` is the Mac's tailnet IPv4 from `tailscale status --json` for its pinned node ID at that moment.
`-F /dev/null`: no user or system ssh config adds options (a `ProxyCommand`, another identity, another known_hosts).
`HostKeyAlias`: the host key is looked up under `[ssh] receiver_id` (required in the config, e.g. `mac-receiver`), so the
pinned known_hosts line MUST use that alias, not an IP: `mac-receiver ssh-ed25519 AAAA…`. A line keyed by the tailnet IP
no longer matches (exit 255, "receiver identity check failed"), and the pin does not move when the Mac's IP does. One JSON line per request and reply (at most
64 KiB); `hello` (nonce, receiver id, console), `deliver` (target id, `value_b64`), `check` (present). The server uses one ssh
session per request. Exit 255 maps to "receiver identity check failed". Replies carry no value, length or digest.

### The real VPN item cannot be read back

Measured by the Mac lead, 2026-12-02: the VPN's System-Settings keychain item lets ONLY Apple's VPN tools decrypt it, so
the Mac helper can overwrite it but never read it back. For kind `macos_vpn_shared_secret` the receiver's deliver reply is
`{"ok":true,"verified":false,"written":<n items>}` and `check` answers `present` from the item's attributes only. lucina-rs
takes that as done, unverified: `status: "done"`, `verified: false`, reason "written; macOS lets only its VPN tools read
it, so connecting the VPN is the proof", and the timeline says "written, not verified". For
`macos_vpn_shared_secret_canary` (and any other kind) `verified: false` stays a refusal.

The broker's `exec` reply is exactly `{"env":{"V":"…"}}` (infisical-mcp `src/broker/mod.rs`); `broker_call` returns it as
`result`. Anything else is a `broker_bad_reply` refusal.

## Decisions (owner)

- 2026-11-30: no card over the authenticated MCP when the caller carries the `secrets` capability.
- 2026-12-01: the presence gate: Mac, iPhone and Juno are his daily devices; one online and proving itself is enough.

## Risk accepted, in plain words

Without the phone step, anything holding an MCP login with the `secrets` capability, or a chat model talked into it by a
page or message it reads, can make Lucina place his secrets on his own listed targets while one of his devices is online.
The limits are the fixed list (only his targets, only the refs listed for each, only sealed destinations), the presence
gate, and the audit: every attempt, done or refused, is an entry in his timeline with the secret name, target, caller, card
or "mcp, no card", the presence device, the result and the reason (never a value, length or hash). Chat, Telegram, web and
MCP without `secrets` always need his card.

## Later (design only, nothing built)

- Wi-Fi passphrase: a sealed target kind on the Mac (System keychain AirPort item), same receiver, same gates.
- Mac clipboard: readable by any app, so a card ALWAYS, whoever asks; cleared after a short time by the receiver.
- Service env file: a root-owned `0600` file for a named unit, on nezopt or surya, written by a helper with a fixed path
  per target; card unless `mcp+secrets`; kind stays refused until the file's mode and owner are checked after the write.
- `secret_fill {name, field}` into Lucina's sandbox browser: the server types the value into a named field of the
  already-open Chromium window without the value passing through any tool result; card always, since the page can read it.

## The MCP side (SD-R003 / SD-C001, slice C)

An MCP client (Grok Bot, Claude) asks Lucina to put one of the owner's secrets, BY NAME, on one of his
fixed targets (first: the shared secret of the VPN entry "Vodafone Salerno L2TP" on his Mac). Lucina's
server does the whole job; the client never sends or receives a value.

### The scope

`Scope::Secrets` (`secrets`) in `secretary-mcp`. It is explicit-only, like `agents`, `notebooks` and
`photos`: it is not in `Scopes::default_grant()`, a client that asks for nothing in particular never
gets it, and no other scope implies it (`read`, `chat`, `write`, `computer`, `agents` do not carry it).

Only the owner grants it: by ticking `secrets` on the consent page (unticked by default), or with
`secretary-mcp token issue --scopes …,secrets` / `token add-scope` / `oauth add-scope`.

Tools (listed and callable only with the scope; without it the call returns the usual
insufficient-scope result and nothing is forwarded):

- `secret_deliver {name, target, project?, environment?, path?}`: name `[A-Za-z0-9_.@-]{1,128}`, target
  `[a-z0-9-]{1,64}`, project and environment the same characters as a name (up to 128), path starts with `/`.
  An argument that looks like a value (over its limit, or with whitespace, a control character or `=`)
  is refused with "pass the secret's name, never its value" before anything is forwarded.
- `secret_targets {}`: target ids, labels and kinds.

`secret_request` (scope `chat`) stays as it was; its description now points to `secret_deliver` for a
secret that belongs on one of the owner's devices.

### The forwarding contract

```
MCP client ──tool call──▶ secretary-mcp ──▶ secretary-server (p1) ──▶ lucina-rs (nezopt)
                          validates args    POST /v1/secrets/deliver   POST /api/secretary/secrets/deliver
                          device token +    GET  /v1/secrets/targets   GET  /api/secretary/secrets/targets
                          caller headers
```

- Authentication: the same as `/v1/computer/*`, an owner device token (the MCP service's), and an MCP
  session: `X-Secretary-Caller: mcp:<name>` and `X-Secretary-Caller-Id: <token or grant id>`. Without
  those headers (an app, a bare device token) the routes answer 403.
- The caller headers are trusted only from the MCP service's own device: its device id is pinned in
  `SECRETARY_MCP_DEVICE_ID`, and before any header is read the route checks the authenticated
  identity against it — unset pin answers 503 `secrets_not_set_up`, any other owner device or a web
  session answers 403 `forbidden`. Why: the headers are set by the client itself, but the route signs
  an assertion with `capabilities: ["secrets"]` from them, so they must never be honored for a device
  that is not the one holding the MCP service token.
- The body secretary-server sends to lucina-rs is built, not copied:
  `{name, target, project?, environment?, path?, caller: {kind: "mcp", name, id, capabilities}, assertion}`.
  `caller` comes from the authenticated session only; a `caller` (or `value`, or any other field) in
  the client's arguments is dropped, in secretary-mcp and again in secretary-server.
- Signing (SDV-02): lucina-rs gives the no-card path only to a request with a valid delivery assertion
  (`crates/lucina-assertion`), so secretary-server signs one for every forwarded deliver and sends it in
  the body as `assertion`. It is built from the authenticated session and the body as forwarded:
  caller name and id from the headers above, `capabilities: ["secrets"]` only if the session holds the
  scope (secretary-mcp names the session's scopes in `X-Secretary-Caller-Scopes`; absent means none, and
  nothing in the client's arguments can change it), the same name/target/project/environment/path, a fresh
  random nonce, `iat` now, `exp` iat+120. `caller.capabilities` in the body says the same.
- The signing key is its own Ed25519 key, never the owner-grant key: a PKCS#8 file or a 32-byte seed at
  `SECRETARY_DELIVER_ASSERTION_KEY_FILE` (default `/var/lib/secretary/deliver-assertion.key`), a regular file,
  mode 0600, owned by the service user. Otherwise (or if it is missing) the route answers 503 "secret
  delivery is not set up" and forwards nothing. Setup, once, on p1 as the service user:
  `secretary-server deliver-key init /var/lib/secretary/deliver-assertion.key` (refuses to overwrite) prints
  only the base64 PUBLIC key; put it in lucina-rs's `[mcp] assertion_public_key`.
- lucina-rs's reply is passed through a field whitelist:
  `{status: "done"|"refused"|"pending_card", secret_name, target, reason?, card_id?, verified?}`, plus
  optional `target_label` and `target_kind` (see below). Anything else, a `value` included, is dropped.
  Targets: `{targets: [{id, label, kind}]}`, nothing else.
- The MCP result is one plain sentence:
  - `Done: VODAFONE_SALERNO_L2TP_PSK is in the VPN entry "Vodafone Salerno L2TP" on your Mac.`
  - `Refused: your Mac is locked.`
  - `Pending: the owner has to confirm this on a card first (card …); nothing was written yet.`

### For the lucina-rs run (assumption to confirm)

The example sentence needs the target's label and kind, and the reply contract names only `target`.
secretary-mcp therefore reads two optional fields, `target_label` (e.g. `Vodafone Salerno L2TP`) and
`target_kind` (`vpn` gives "the VPN entry … on your Mac"). If lucina-rs does not send them the sentence
falls back to `Done: NAME is on target "<id>".`.
