#!/bin/sh
# Installs Lucina's Phone screen for ONE account on tetris, rootless and idempotent
# (TM-C024; deploy/tetris/phone/README.md). Run it AS the account that is to hold her Phone: everything
# it writes is inside that home, and it asks for no elevation at all — the Android container is already
# up as the distro's own system unit, and a user manager needs no privilege to run its own units.
#
#   sh deploy/tetris/phone/install-user-phone.sh
#
# What lands where:
#   ~/.local/libexec/lucina-android-session-run   the Xvfb + cage + Waydroid launcher
#   ~/.config/lucina-spacesd/android.token        the spacesd credential, made once, 0600
#   ~/.config/systemd/user/lucina-android-session.service
#   ~/.config/systemd/user/lucina-spacesd-android.service
set -eu
CDPATH=

here=$(cd "$(dirname "$0")" && pwd)
home=${HOME:?HOME must name the account to install for}
libexec=$home/.local/libexec
confdir=$home/.config/lucina-spacesd
unitdir=$home/.config/systemd/user
# The file CUA_ENV_TOKEN_FILE names in the unit, spelled once: deploy/tetris/test-tetris.sh checks the
# unit and this installer mean the same path.
cred=$confdir/android.token

for need in systemctl od; do
    command -v "$need" > /dev/null 2>&1 || {
        printf 'install-user-phone: %s is missing; her Phone cannot be installed without it\n' "$need" >&2
        exit 1
    }
done
for f in lucina-android-session-run lucina-android-session.service lucina-spacesd-android.service; do
    [ -f "$here/$f" ] || {
        printf 'install-user-phone: %s is missing beside this script\n' "$f" >&2
        exit 1
    }
done
# A user manager has to be reachable: no run dir means no session bus to install into. A non-interactive
# ssh of the account reaches it with XDG_RUNTIME_DIR absent from the environment even though logind has made
# the directory, so the directory is looked for before the run is refused; only a test moves where it is.
run_dirs=${INSTALL_RUN_DIRS:-/run/user}
own_run_dir=$run_dirs/$(id -u)
if [ -z "${XDG_RUNTIME_DIR:-}" ] && [ -d "$own_run_dir" ]; then
    XDG_RUNTIME_DIR=$own_run_dir
    export XDG_RUNTIME_DIR
    printf 'install-user-phone: XDG_RUNTIME_DIR was not in the environment; using %s\n' "$XDG_RUNTIME_DIR"
fi
[ -n "${XDG_RUNTIME_DIR:-}" ] || {
    printf 'install-user-phone: XDG_RUNTIME_DIR is not set; run it from a real login of this account\n' >&2
    exit 1
}

install -d -m 0755 "$libexec" "$confdir" "$unitdir"
install -m 0755 "$here/lucina-android-session-run" "$libexec/lucina-android-session-run"
install -m 0644 "$here/lucina-android-session.service" "$unitdir/lucina-android-session.service"
install -m 0644 "$here/lucina-spacesd-android.service" "$unitdir/lucina-spacesd-android.service"
printf 'install-user-phone: the launcher and the two units are in place\n'

# The spacesd credential: 32 random bytes, written once and never overwritten. A second run keeps the
# file that is there, because nezopt's env and any paired viewer already hold this value.
if [ -s "$cred" ]; then
    printf 'install-user-phone: keeping the credential that is already there\n'
else
    (umask 077; od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$cred")
    printf 'install-user-phone: a new credential is at %s; copy it to nezopt once\n' "$cred"
fi
# The directory is the account's own; the file alone must not be readable by anyone else.
chmod 0700 "$confdir"
chmod 0600 "$cred"

# Her Phone is to stay up after this ssh session closes, and a user manager is only kept running over
# logout for an account logind lingers. It is asked for and not insisted on: an account already lingering
# says no, and an installation that left the files in place is worth having either way — the units come
# back up with the next login of the account regardless.
loginctl enable-linger "$(id -un)" 2> /dev/null || true

systemctl --user daemon-reload
for u in lucina-android-session.service lucina-spacesd-android.service; do
    systemctl --user enable --now "$u"
    printf 'install-user-phone: %s is enabled and started\n' "$u"
done
printf 'install-user-phone: her Phone answers on 127.0.0.1:3213; check it with\n'
printf 'install-user-phone:   systemctl --user status lucina-android-session.service lucina-spacesd-android.service\n'
printf 'install-user-phone:   (nezopt reaches it as direct:127.0.0.1:32182 through its tunnel unit)\n'
