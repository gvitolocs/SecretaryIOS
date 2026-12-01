# Secret deliver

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
- The body secretary-server sends to lucina-rs is built, not copied:
  `{name, target, project?, environment?, path?, caller: {kind: "mcp", name, id, capabilities: ["secrets"]}}`.
  `caller` comes from the authenticated session only; a `caller` (or `value`, or any other field) in
  the client's arguments is dropped, in secretary-mcp and again in secretary-server.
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
