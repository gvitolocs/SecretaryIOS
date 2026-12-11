# Browser secret fill (LucinaNet on tetris)

Lucina types a secret from Lucina secrets into a field of her own browser (LucinaNet on tetris,
display `:99`) without the value reaching a model, a log, an argv or a reply.

## Use

1. Read the tab: `lucinet-ctl tree` (computer_bash on tetris). Note the field's 16-hex node id.
2. `secret_run` with the secret's name, project, environment, a two-step plan and
   `run: ["/home/nez/.local/bin/lucinet-fill", "--node=<id>", "--host=<expected host>"]`
   (`"--submit"` presses Enter after a successful fill).
3. The answer is one JSON line: `ok`, `role`, `host`, `filled`, `submitted`, or `error`/`why`.

## Path of the value

- `secret_run` (lucina-secrets `plan::run_command`) resolves the secret and puts it only in
  `LUCINA_SECRET` of `lucinet-fill` (deploy/lucina-rs/lucinet-fill, installed in ~/.local/bin).
- `lucinet-fill` removes it from its environment and runs a fixed command over `ssh tetris`
  (`/usr/local/bin/lucinet-fill-secret --node … --host …`), writing the value to its stdin.
- `lucinet-fill-secret` (deploy/tetris/lucinet-fill-secret, installed root:root 0755 in
  /usr/local/bin) drops to the user owning the LucinaNet socket and checks, in order:
  https (or http://localhost) on the expected host or a subdomain (`--host data` only for a
  `data:` test page); the node is a text, email, search or password input; lucina-ax focuses it
  and the page confirms `document.activeElement` is that input. Then it activates the Lucinet
  window and runs `xdotool type --file -`. It reports whether the field has a value, never the
  value or its length.

## What did not change

- `secret_run` still refuses shells (`sh`, `bash`, `ssh`, `sudo`, `env`, …) and shell syntax in
  arguments (`plan::check_run`, test `the_browser_fill_is_a_tool_and_ssh_is_not`).
- lucina-ax still refuses `set_value` on a password field (`rules.rs` `decide`): text the model
  knows never goes into a password field. This path carries only a value from the vault.

## Purposes

Each secret can say what it is for: `[purposes]` in secrets.toml (`NAME = "…"`), plus purposes
recorded from a `secret_request` card's reason when the owner saves it (kept in
`secret-purposes.json` beside the audit log, 0600). Lucina's secrets status lists them as
`for: …`. A purpose that looks like a value is not kept.
