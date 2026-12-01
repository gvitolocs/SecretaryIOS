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
 7. receiver replies verified; `check` confirms the keychain item exists
 8. reply {status, secret_name, target, reason?, card_id?, verified?}; one timeline entry for the attempt, whatever it was
```

Order matters: nothing is read from the broker until the card (if any), the presence gate and the Mac's console state have
passed. A refusal before step 5 means the value was never fetched.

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
- The caller block is set by the forwarding server from the authenticated session. Lucina's own chat tool sets
  `{kind: "chat", name: "lucina", capabilities: []}` itself, so the model cannot claim more. Slice C (p1) must forward
  `kind: "mcp"` and the session's real capabilities only for an authenticated MCP login, and `kind` of its own otherwise.
- The broker token is a dedicated caller, `svc-lucina-deliver` (class services, `bind_unit` lucina-rs.service, exec grant on
  exactly the listed refs), read from `LUCINA_SECRET_DELIVER_TOKEN_FILE`. The broker logs the read (op exec, caller, ref).
- Broker error text is never echoed: only fixed plain reasons ("Lucina has no access to that secret", "the secret store is
  unreachable").

## Where the value exists, and for how long

| place | how long |
|---|---|
| broker reply (read from the unix socket) | until the parse; the buffer is zeroized, the parsed reply's strings are wiped after the value is moved out |
| `lucina_secrets::SecretValue` in `Deliverer::fetch` / `run` | from the read to the end of `run`; zeroized on drop. Registered with the redactor on read |
| deliver line (`Zeroizing<Vec<u8>>`, base64 inside the JSON line) | built in one allocation, wiped after the write to ssh stdin |
| ssh child's stdin pipe | until the child reads it |
| the Mac (receiver, helper stdin, keychain item) | the Mac slice; the keychain item is the destination |

It is never in: a prompt or reply, a tool argument or result, an HTTP reply, the timeline, a log, an ops record, an error
text, argv, or a child's environment (ssh runs with an empty environment). The canary self-test in
`secret_deliver/flow_tests.rs` checks replies, errors, timeline, captured tracing, ssh argv and ssh environment on success,
refusal, card expiry, broker failure, receiver failure and a locked Mac, and a second test plants a canary in each sink to
prove the check fails when it should. Limits: the `String` inside the broker's `serde_json::Value` is wiped but the kernel
socket buffers and the Mac side are outside this process; `SecretValue` uses `secrecy`.

## Protocol v1 (server to Mac receiver, fixed by the lead)

SSH only: `ssh -T -o BatchMode=yes -o IdentitiesOnly=yes -i <deliver_key> -o StrictHostKeyChecking=yes -o
UserKnownHostsFile=<pinned_known_hosts> -o ConnectTimeout=8 <user>@<ip>`, no remote command; `<ip>` is the Mac's tailnet
IPv4 from `tailscale status --json` for its pinned node ID at that moment. One JSON line per request and reply (at most
64 KiB); `hello` (nonce, receiver id, console), `deliver` (target id, `value_b64`), `check` (present). The server uses one ssh
session per request. Exit 255 maps to "receiver identity check failed". Replies carry no value, length or digest.

Assumption to confirm: the broker's `exec` reply is `{"ok":true,"result":{"env":{"V":"…"}}}` (`broker_call` returns
`result`); the code also accepts `result.V`.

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
