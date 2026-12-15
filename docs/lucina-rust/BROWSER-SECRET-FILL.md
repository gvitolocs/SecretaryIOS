# Browser secret fill (LucinaNet on tetris, and any window)

Lucina types a secret from Lucina secrets into one field of her own browser (LucinaNet on tetris,
display `:99`) or into one visible window of that desktop, without the value reaching a model, a
log, an argv or a reply.

## Use

The MCP tool `computer_lucina_secret` (scope `computer`, `crates/secretary-mcp/src/computer.rs`)
does all of it. It builds the plan and the `run` argv itself, sends them to
`/v1/secrets/run`, and answers in words from what the fill printed — never from the value.

    computer_lucina_secret
      name              AU_UNI_PASSWORD        (required, 1-256 of [A-Za-z0-9_.@-])
      project           lucina                 (default)
      environment       prod                   (default)
      path              /                      (default, the folder in the reference)
      reason            "Sign the owner in…"   (required, 1-500, no control characters)
      from              claude-code            (optional, at most 120 characters)
      target            lucinanet | window     (default lucinanet)
      host              login.microsoftonline.com   (lucinanet: required, window: refused)
      node              00000000000053a0       (lucinanet: required, 16 lowercase hex)
      window_title      "Sign in - Outlook"    (window: required, lucinanet: refused)
      click_x, click_y  120, 240               (window only, both or neither, each 0-4096)
      clear_first       true                   (ctrl+a before typing; false appends)
      submit            false                  (true presses Enter after a successful fill)
      request_if_missing true                  (see below)

### `--target=lucinanet` (the default)

One field of LucinaNet, named by its node id and the host of the page. Read the tab first:
`lucinet-ctl tree` (computer_bash on tetris) gives the field's 16-hex node id. The same call as
before the window target existed still works: `--node` and `--host` alone mean
`--target=lucinanet`.

### `--target=window`

Any visible window of the tetris desktop; LucinaNet need not be running. `window_title` is
matched as a literal, case-insensitive substring of a window's title — never a regular
expression, never a guess. Zero matches answer `no_window`; more than one answer
`ambiguous_window` and nothing is typed, so give a more exact title. The tool carries the title
to tetris as URL-safe base64 (`--window-b64=…`), which is why `plan::check_run` is untouched:
base64 is `[A-Za-z0-9_-]`, so no shell text ever reaches an argv. `click_x`/`click_y` focus a
field before typing when the window does not focus it on activation.

### What the tool sends

    POST /v1/secrets/run
      { "name", "project", "environment", "path", "plan", "run", "from", "asking_client" }

`run` starts at `/home/nez/.local/bin/lucinet-fill`, then one `--flag=value` token per setting —
no shell, no quoting, no value. `plan` is the two steps the run is allowed to follow
("find … then run …"); it names the secret and the tool and never the value. Both are checked
with `lucina_secrets::plan::check` and `check_run` before anything is sent.

### `request_if_missing`

When `/v1/secrets/run` answers `secret_not_found` and `request_if_missing` is true (the default),
the tool sends the same settings plus `reason` to `POST /v1/secrets/request` and says the secret
is not there yet and that a `secret_request` card went to the owner. With
`request_if_missing: false` it stops with an error instead and asks nothing. A refusal the
backend gives for another reason (`denied`, `unauthorized`, `secrets_unconfigured`, …) is passed
through in words.

## Path of the value

- `secret_run` (lucina-secrets `plan::run_command`) resolves the secret and puts it only in
  `LUCINA_SECRET` of `lucinet-fill` (deploy/lucina-rs/lucinet-fill, installed in ~/.local/bin).
- `lucinet-fill` removes it from its environment and runs a fixed command over `ssh tetris`
  (`/usr/local/bin/lucinet-fill-secret --target … …`), writing the value to that command's stdin.
  Every flag is matched against a strict pattern before `ssh` is started, and each is quoted
  separately, so the remote command is a program and its arguments.
- `lucinet-fill-secret` (deploy/lucina-rs/lucinet-fill-secret, installed root:root 0755 in
  /usr/local/bin) drops to the desktop user — the owner of `/run/voxl/Xauthority` or of a
  LucinaNet socket, else `tetris` — and checks, in order.

  For `--target=lucinanet`: https (or http://localhost) on the expected host or a subdomain
  (`--host data` only for a `data:` test page); the node is a text, email, search or password
  input; lucina-ax focuses it and the page confirms `document.activeElement` is that input. Then
  it activates the Lucinet window and runs `xdotool type --file -`.

  For `--target=window`: the title is URL-safe base64 decoding to 2-120 printable ASCII
  characters; every visible window is listed with `xdotool search --onlyvisible --name "."` and
  read with `xdotool getwindowname`; exactly one title must contain it. That window is
  activated, optionally clicked at `--click=x:y`, optionally cleared with ctrl+a, and typed into
  with `xdotool type --clearmodifiers --delay 8 --file -`.

  Either way it reports whether the field has a value, never the value or its length.

## What did not change

- `secret_run` still refuses shells (`sh`, `bash`, `ssh`, `sudo`, `env`, …) and shell syntax in
  arguments (`plan::check_run`, test `the_browser_fill_is_a_tool_and_ssh_is_not`, and
  `every_browser_fill_argv_shape_passes` for every shape `computer_lucina_secret` builds).
- lucina-ax still refuses `set_value` on a password field (`rules.rs` `decide`): text the model
  knows never goes into a password field. This path carries only a value from the vault, typed
  as keyboard input the way a password manager's auto-type does.
- `ComputerLucinaSecretArgs` denies unknown fields: there is no way to ask the tool for a value,
  an environment variable or an argv of its own. `value`, `secret`, `password` and `env` are
  refused as unknown (`a_value_cannot_be_asked_for`).

## The answer the model sees

One JSON line per fill, filtered to `ok`, `target`, `role`, `host`, `window`, `filled`,
`submitted`, `error`, `why`. The tool then says, for example:

    Typed `AU_UNI_PASSWORD` into LucinaNet on login.microsoftonline.com (its password_input
    field); the field is filled, and Enter was pressed.

or, when nothing was typed:

    `AU_UNI_PASSWORD` was not typed into a window on the tetris desktop (exit 1,
    ambiguous_window: more than one visible window has that text in its title). …

`format.rs` `computer_lucina_secret` turns the JSON into those words; `fill_error` names every
error code. Neither ever prints a value.

## Tests

- `crates/secretary-mcp/src/computer.rs`: settings accepted and refused, exact argv for both
  targets, the title as URL-safe base64, the plan's shape, and the four backend scenarios against
  a running mock secretary-server (filled, asked for, refused, reported).
- `crates/lucina-secrets/src/plan.rs`: every `lucinet-fill` argv shape passes `check_run`, and a
  shell or a metacharacter in any flag still fails.
- `deploy/lucina-rs/test_lucinet_fill.py`: both scripts' CLI, title decoding, `no_window`,
  `ambiguous_window`, activation, click, clearing, typing, submit — and the value never appears in
  stdout or stderr, not even on an error.

## Purposes

Each secret can say what it is for: `[purposes]` in secrets.toml (`NAME = "…"`), plus purposes
recorded from a `secret_request` card's reason when the owner saves it (kept in
`secret-purposes.json` beside the audit log, 0600). Lucina's secrets status lists them as
`for: …`. A purpose that looks like a value is not kept.