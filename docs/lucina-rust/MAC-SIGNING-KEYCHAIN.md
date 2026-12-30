# Mac Signing Keychain Pipeline (`MacAarhus`)

Permanent, zero-exposure code-signing unlock pipeline for headless macOS builds on `MacAarhus`,
following the same two-half `secret_run` model as [BROWSER-SECRET-FILL.md](BROWSER-SECRET-FILL.md).

## Why `login.keychain-db` fails over SSH

1. `login.keychain-db` is encrypted with the macOS login password, which `lucina-secrets` (`HARD_DENY`)
   intentionally refuses to read or pass to any agent.
2. macOS `sshd` places every SSH connection in a separate ephemeral audit session (`asid`), so
   unlocking a keychain in SSH session #1 is invisible to SSH session #2.

## Architecture

1. **Dedicated least-privilege keychain** on `MacAarhus`:
   `~/Library/Keychains/ios-signing.keychain-db`
   - Holds **only** the `Apple Development` code-signing identity (no Apple ID, login, or personal secrets).
   - Partition list `apple-tool:,apple:,codesign:` and `no-timeout` (stays unlocked until `MacAarhus` reboots).
   - Protected by its own random 32-character passphrase stored in Infisical at
     `secret://lucina/prod/#MACAARHUS_SIGNING_KEYCHAIN_KEY`.
2. **Lucina `secret_run` helper (`deploy/lucina-rs/mac-signing-unlock` → `~/.local/bin/mac-signing-unlock`)**:
   - Invoked by any agent via Lucina MCP `secret_run` — the passphrase never enters prompts, logs, argv, or replies.
   - Pipes `LUCINA_SECRET` strictly over SSH stdin to `/usr/local/bin/mac-signing-unlock-remote` on `MacAarhus`.
3. **Native macOS remote unlocker (`deploy/lucina-rs/mac-signing-unlock-remote.c` → `/usr/local/bin/mac-signing-unlock-remote`)**:
   - Compiled with `clang -O2 -framework Security -framework CoreFoundation` (`root:wheel 0755`).
   - Re-execs inside `user/502`'s persistent `launchd` security session (`launchctl asuser 502`).
   - Calls `Security.framework`'s `SecKeychainOpen` + `SecKeychainUnlock` natively in C and scrubs the stack buffer with `memset_s()` (zero `ps` argv exposure).
   - Verifies real `codesign` execution with `--verify` and returns one JSON line.
4. **Signing runner (`deploy/lucina-rs/mac-sign-exec` → `/usr/local/bin/mac-sign-exec`)**:
   - Runs `xcodebuild` / `codesign` inside `user/502`'s persistent `launchd` session so every SSH call shares the unlocked keychain.
   - If the keychain is locked (e.g. after reboot), exits `75` with `SIGNING_KEYCHAIN_LOCKED`.

## One-time bootstrap

Run once from the Linux workstation:

```bash
bash deploy/lucina-rs/setup-mac-signing-keychain.sh
```

Then save the generated `MACAARHUS_SIGNING_KEYCHAIN_KEY` into Infisical (`lucina` / `prod` / `/`) via the `secret_request` card.

## Usage by any agent

1. Unlock (only needed after a `MacAarhus` reboot, or if `mac-sign-exec` exits `75`):
   Call Lucina MCP `secret_run`:
   - `name`: `MACAARHUS_SIGNING_KEYCHAIN_KEY`
   - `project`: `lucina`, `environment`: `prod`, `path`: `/`
   - `run`: `["/home/nez/.local/bin/mac-signing-unlock", "--host=MacAarhus", "--verify"]`
2. Build & sign over SSH with zero prompts:
   ```bash
   ssh MacAarhus 'mac-sign-exec --cwd ~/Projects/SecretaryIOS/ios -- xcodebuild ...'
   ```
