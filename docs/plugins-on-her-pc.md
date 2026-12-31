# Maps, Reader and Pixiv on her PC

Three small services that used to need the AI server to be awake. Each listens on this machine's loopback only; the
Caddy beside them adds the gateway key. All settings that are not secret are in `/etc/<name>/env`.

1. Build: `cargo zigbuild --release -p secretary-maps -p secretary-nclient --target aarch64-unknown-linux-gnu.2.41`,
   and the same with `--manifest-path crates/secretary-pixiv/Cargo.toml` for Pixiv, which is not in the workspace.
2. Programs to `/usr/local/bin`, `deploy/<name>/<name>-tetris.service` as `<name>.service` to `/etc/systemd/system`, keys (0600, root) to `/etc/<name>/`.
3. Data to `/var/lib/private/<name>`: `tiles`, `assets` and `gazetteer` for maps; `owners` and `signing.key` for the
   other two (`tags.json` for the Reader). The service takes ownership at its first start.
4. Pixiv keeps its sign-in in `/var/lib/private/secretary-pixiv/refresh-token` (0600), because this machine has no
   secrets broker (`PIXIV_TOKEN_FILE`, docs/pixiv.md).
5. `systemctl enable --now`, ask each one on its loopback port with its key, and only then point its routes in the
   Caddy snippet at `127.0.0.1`.

Undo: the routes back to the address before, and start the user unit of the same name on the AI server.

Not working from here: saving a picture to the Gallery (Reader, Pixiv). The library answers on the AI server, and both
services only accept a library on their own loopback.
