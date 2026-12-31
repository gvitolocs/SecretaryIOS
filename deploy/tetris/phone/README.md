# Lucina's Phone on tetris (TM-C024)

Her two computers are two `cua-spacesd` spaces (deploy/tetris/README.md, "Lucina's two computers"). Her
**Computer** is the phone's own desktop, `:99`, and its spacesd is already up on tetris. This directory is the
**Phone** half, which was missing: Waydroid's screen on a display of its own, and a spacesd on it, answering on
`127.0.0.1:3213`.

```
Xvfb :100, 540x1200 (the phone's own aspect), -nolisten tcp                     lucina-android-session-run
   -> cage on it, x11 backend, no local input, drawn in software, its client this same script again
      -> waydroid session start + show-full-ui, on cage's Wayland socket         lucina-android-session-run --inside-cage
         -> cua-spacesd on :100, listening on 127.0.0.1:3213                     lucina-spacesd-android.service
            -> nezopt's tunnel unit: 127.0.0.1:32182 -> tetris 127.0.0.1:3213
               -> lucina-rs: LUCINA_CUA_ANDROID_SPACE=direct:127.0.0.1:32182
```

| File | What it is |
|---|---|
| `lucina-android-session-run` | the launcher, in two runs of one file: Xvfb `:100` at 540x1200x24 with `-nolisten tcp`, cage on it, and — as cage's own client, `--inside-cage` — the Waydroid session and its UI; it owns its children and stops what it started |
| `lucina-android-session.service` | user unit for that launcher (`~/.config/systemd/user/`) |
| `lucina-spacesd-android.service` | user unit for `/usr/local/bin/cua-spacesd` on `:100`, loopback `:3213`, QUIC and the mesh off, audio off |
| `lucina-phone-touch@.service` | system unit for `/usr/local/bin/lucina-phone-touch` (`crates/lucina-phone-touch`): a press on `:100` reaches Android's touch device as a finger, so web pages scroll; the instance name is the account |
| `install-user-phone.sh` | the installer: **no sudo**, and it does nothing outside the home of the account running it |

Apart from that helper nothing here is built from this tree, and nothing is pushed: `cua-spacesd`, Waydroid, cage and Xvfb are tetris's own
software, already installed on the phone (lineage-20.0 arm64, `MAINLINE`). `tetris-receive` does not take them.

## The finger (one step as root)

`cargo zigbuild --release -p lucina-phone-touch --target aarch64-unknown-linux-gnu.2.36`, the binary to
`/usr/local/bin/lucina-phone-touch`, the unit to `/etc/systemd/system/`, then
`systemctl enable --now lucina-phone-touch@<account>`. Android's `/dev` is in another mount namespace, which is why
this one is a system unit. `persist.waydroid.fake_touch` is not enough on its own: it changes the event's source but not
its tool, and a web view goes by the tool.

## On tetris: install it (no root)

The account that runs her Phone is the owner's own login account on the phone, not the `lucina-svc` backends use —
the Android screen is a display and a session, and the container manager it talks to is already up as a system unit.
Copy this directory to the phone and run, as that account:

```sh
sh deploy/tetris/phone/install-user-phone.sh
```

It installs the launcher to `~/.local/libexec/`, the two units to `~/.config/systemd/user/`, and makes
`~/.config/lucina-spacesd/android.token` — 32 random bytes, `0600`, **only if it is not already there**, so a second
run never changes the value nezopt and any paired viewer already hold. Then it asks logind to linger the account — so
her Phone outlives the ssh session that installed it — and `daemon-reload` and `enable --now` both units. A run from a
non-interactive ssh, where the environment names no `XDG_RUNTIME_DIR` but logind has made the run dir of the uid
anyway, takes that directory and installs as any other run; with neither, it refuses before it changes anything.

The Android session is started *inside* cage, never before it: `waydroid session start` comes up as a Wayland client
and dies at once when no compositor has published a socket yet, which on a login that runs no desktop is exactly what
happens. Cage makes that socket, so it runs the launcher a second time as its own client and the session starts there.
The account is not on tetris's render group, so the nested compositor is told to draw in software
(`WLR_RENDERER=pixman`, `LIBGL_ALWAYS_SOFTWARE=1`) instead of retrying a GPU it cannot open.

Check it, in this order:

```sh
systemctl --user status lucina-android-session.service lucina-spacesd-android.service
ss -ltnp | grep 127.0.0.1:3213                 # spacesd is listening on loopback only
WAYDROID_DISPLAY=:100 xdpyinfo -display :100    # the screen exists at 540x1200
waydroid status                                 # Session: RUNNING
```

The picture is 540x1200 because that is the phone's own aspect: a viewer showing her Phone should look like a
phone, and the touch coordinates cua-spacesd maps are then one-to-one with what the owner sees. Android is slow to
boot after the container starts, so the launcher polls the `sys.boot_completed` property for up to 90 s (waydroid
1.6.3 has no BOOT-wait subcommand) and shows whatever the session gives after that rather than failing. It then
holds on the running session itself — `waydroid show-full-ui` is only a one-shot call that focuses the UI and returns,
never the thing that keeps the screen alive.

A session does not follow the compositor it was raised on. `waydroid session start` binds to the `WAYLAND_DISPLAY`
it found at its own start and never changes it, so a session that outlives its cage — what `systemctl --user restart`
leaves behind whenever the old cage was killed rather than stopped — shows its UI on a socket that no longer exists.
The launcher therefore stops any session it finds running (waiting, briefly, for it to come down) and raises its own
on the socket the new cage just made, rather than joining the old one and logging a dark screen as "already running".

### Making the picture 540x1200 (cage and Waydroid both default to something else)

Two things stand between the Xvfb screen and a phone-sized image. The launcher handles both, and each is a
best-effort nicety that can never take the launch down:

- **cage clips the screen.** wlroots' X11 backend opens its window inside Xvfb at a hardcoded `1024x768+0+0`
  regardless of the screen size, so the right of the phone is cut off and a black band sits below y=768. Once
  the window appears, the launcher lists the display's children with `xwininfo -root -children -display :100`,
  skips the cursor overlay (`Cua.AgentCursorOverlay`), and puts the surface back where it belongs:
  `DISPLAY=:100 xdotool windowmove "$wid" 0 0 windowsize "$wid" "$width" "$height"` — the display has to be named
  for `xdotool` too (as `-display` names it for `xwininfo`), because the unit starts the launcher with no `DISPLAY`
  of its own. It polls for up to ~15 s; if the tools are missing, no window shows in time, or the nudge is refused,
  it leaves the window exactly as cage drew it and says what `xdotool` answered.
- **Waydroid ignores the aspect.** Android sizes its display to the host panel unless the persistent properties
  agree with the screen. Once the session answers `RUNNING`, the launcher aligns them —
  `waydroid prop set persist.waydroid.width "$width"` and `...persist.waydroid.height "$height"` — but only
  when `waydroid prop get` reads them cleanly and they are not already that value. The properties are
  persistent, so one aligned run carries the size into the next boot. Both numbers are parsed from
  `ANDROID_GEOMETRY` (default `540x1200x24`), never hardcoded a second time.

```sh
sudo apt install xdotool x11-utils      # the window nudge only; her Phone runs fine without either
```

Nothing here is installed as root and none of it needs `sudo` to run: the launcher touches `waydroid`, `xdotool`
and `xwininfo` only as the login user, and the install script stays inside that account's home. The single root
step anywhere in this runbook is the optional image fix below (`sudo waydroid upgrade --offline`), and it is only
there if a black screen leads you to it — on a phone Lucina owns outright, where the account already carries
`tetris ALL=(ALL) NOPASSWD: ALL`, that owner is the only one who would run it. This directory installs no sudo
rule of its own.

### If the screen comes up black (no GPU writeable on the headless display)

Under Xvfb + cage there is no hardware GPU behind the Wayland socket, so on some builds surfaceflinger cannot get a
buffer it can write and the UI stays black. `~/.local/share/waydroid/data/data/misc/tombstones/` then fills with
`surfaceflinger` crashes reading `output buffer not gpu writeable`. The fix is to make Android render in software too,
by forcing the default gralloc and the SwiftShader EGL driver. Edit `/var/lib/waydroid/waydroid.cfg` (root) and put
these under `[properties]`:

```
[properties]
ro.hardware.gralloc=default
ro.hardware.egl=swiftshader
```

Then push the change into the already-installed image offline and start her Phone again:

```
sudo waydroid upgrade --offline
systemctl --user restart lucina-android-session.service
```

**To stop it:** `systemctl --user disable --now lucina-spacesd-android.service lucina-android-session.service`.
The installed files stay; deleting them by hand is the only removal, and it is safe — nothing else on the phone uses
`:100`. The linger the installer asked for stays too, since it is a setting of the account and not of her Phone: undo
it with `loginctl disable-linger $(id -un)` if the account is to stop running its units over logout.

## The same two units as system units (only if the screen must outlive the login)

A user unit is the default here: it needs no root, and the manager is already up. If the owner wants her Phone up
before anyone logs in, the matching system units are the same files with two lines added to `[Service]` and the
container named as a real dependency (a system manager may order against one, a user manager may not):

```
# /etc/systemd/system/lucina-android-session.service  (and lucina-spacesd-android.service beside it)
[Unit]
After=network.target waydroid-container.service
Wants=waydroid-container.service

[Service]
User=TETRIS_LOGIN_USER
RuntimeDirectory=waydroid
```

`TETRIS_LOGIN_USER` is the name of the account (capitals because the value is the owner's to fill in);
`RuntimeDirectory` must point at the same run dir the container manager uses, or the session cannot reach it. The
credential path in the unit is `%h`-relative, so it resolves to that account's home either way. Nothing in this
repository installs the system copies — this is a note, not a step.

## On nezopt: the four names and the tunnel

`lucina-tetris-tunnel.service` on nezopt already forwards both phone spaces to nezopt's own loopback:
`127.0.0.1:32181 -> tetris:3211` (her Computer) and `127.0.0.1:32182 -> tetris:3213` (her Phone). The two MCP proxies
are `lucina-cua/scripts/tetris-cua-mcp.sh` and `lucina-cua/scripts/tetris-android-cua-mcp.sh`, the second of which
targets `direct:127.0.0.1:32182`. What is left is `lucina-rs.service`'s environment
(`/home/nez/.config/lucina-rs/lucina.env`, which the unit reads), four names:

```
LUCINA_CUA_WORKSPACE_SPACE=direct:127.0.0.1:32181
LUCINA_CUA_WORKSPACE_SHELL=/home/nez/Projects/Lucina/lucina-cua/scripts/tetris-cua-mcp.sh
LUCINA_CUA_ANDROID_SPACE=direct:127.0.0.1:32182
LUCINA_CUA_ANDROID_SHELL=/home/nez/Projects/Lucina/lucina-cua/scripts/tetris-android-cua-mcp.sh
```

`direct:127.0.0.1:<port>` names the address itself: no registry lookup, no container, so no `docker start` and no
image to keep. Then restart the server and check both from the app:

```sh
systemctl --user restart lucina-rs.service
systemctl --user is-active lucina-rs.service
```

**What the owner sees:** Plugins gains a card beside "Lucina's computer" — **Lucina's phone**, `/phone` on the web
and the same screen opened on `sandbox=android` in the app. Nothing new is served for it: both ask `/v1/computer/*`
for the android space, which is what these two units put on the wire.

**Rollback:** unset the two `..._SPACE` names (their defaults are nezopt's two Docker containers), restart
`lucina-rs.service`, `docker start` the containers. Nothing on tetris has to be undone — `:100` and `:3213` simply
stop being called, and the units can stay up.
