#!/usr/bin/env bash
# One-time interactive bootstrap to migrate ONLY the Apple Development signing identity on MacAarhus
# out of login.keychain-db into a dedicated ~/Library/Keychains/ios-signing.keychain-db, compile and
# install /usr/local/bin/mac-signing-unlock-remote and /usr/local/bin/mac-sign-exec on MacAarhus,
# unlock the new keychain in user/502's persistent security session, and verify codesign works.
#
# Run once from your Linux workstation (macos):
#   bash deploy/lucina-rs/setup-mac-signing-keychain.sh
set -euo pipefail

REPO="$(cd "$(dirname "$0")/../.." && pwd)"
HOST="${1:-MacAarhus}"

echo "==> 1/4 Installing /usr/local/bin/mac-signing-unlock-remote and /usr/local/bin/mac-sign-exec on $HOST..."
if [[ -f "$REPO/deploy/lucina-rs/mac-signing-unlock-remote.c" && -f "$REPO/deploy/lucina-rs/mac-sign-exec" ]]; then
  ssh "$HOST" 'sudo install -d -m 0755 /usr/local/bin'
  ssh "$HOST" 'cat > /tmp/mac-signing-unlock-remote.c && clang -O2 -Wall -Wextra -framework Security -framework CoreFoundation -o /tmp/mac-signing-unlock-remote /tmp/mac-signing-unlock-remote.c && sudo install -o root -g wheel -m 0755 /tmp/mac-signing-unlock-remote /usr/local/bin/mac-signing-unlock-remote && rm -f /tmp/mac-signing-unlock-remote /tmp/mac-signing-unlock-remote.c' < "$REPO/deploy/lucina-rs/mac-signing-unlock-remote.c"
  ssh "$HOST" 'sudo tee /usr/local/bin/mac-sign-exec >/dev/null && sudo chown root:wheel /usr/local/bin/mac-sign-exec && sudo chmod 0755 /usr/local/bin/mac-sign-exec' < "$REPO/deploy/lucina-rs/mac-sign-exec"
else
  ssh "$HOST" 'test -x /usr/local/bin/mac-signing-unlock-remote && test -x /usr/local/bin/mac-sign-exec'
fi

echo "==> 2/4 Generating a dedicated 32-character passphrase for ios-signing.keychain-db..."
SIGN_PASS="$(openssl rand -base64 24 | tr '+/' '-_' | tr -d '=')"

echo "==> 3/4 Migrating ONLY the Apple Development identity out of login.keychain-db into ios-signing.keychain-db..."
echo "    (You will be prompted ONCE for MacAarhus's login.keychain-db password to export the signing cert.)"
remote="$(ssh "$HOST" 'mktemp -d /tmp/mac-sign-bootstrap.XXXXXXXX')"
[[ "$remote" =~ ^/tmp/mac-sign-bootstrap\.[a-zA-Z0-9]+$ ]]
trap 'ssh "$HOST" "rm -rf -- $remote" >/dev/null 2>&1 || true' EXIT

printf '%s\n' "$SIGN_PASS" | ssh "$HOST" "umask 077 && cat > $remote/sign.pass"

ssh "$HOST" "cat > $remote/bootstrap.sh" <<'MAC'
#!/usr/bin/env bash
set -euo pipefail
TMPDIR_BOOT="$1"
LOGIN_KC="$HOME/Library/Keychains/login.keychain-db"
SIGN_KC="$HOME/Library/Keychains/ios-signing.keychain-db"
SIGN_PASS="$(cat "$TMPDIR_BOOT/sign.pass")"
P12="$TMPDIR_BOOT/apple-dev.p12"
P12_PASS="$(openssl rand -hex 24)"

if ! security show-keychain-info "$LOGIN_KC" >/dev/null 2>&1; then
  security unlock-keychain "$LOGIN_KC"
fi

# Export ONLY the Apple Development code-signing identity (never Apple ID / login items).
security export -k "$LOGIN_KC" -t identities -f pkcs12 -P "$P12_PASS" -o "$P12"

# Recreate the dedicated signing keychain cleanly with its own passphrase.
rm -f "$SIGN_KC"
security create-keychain -p "$SIGN_PASS" "$SIGN_KC"
security set-keychain-settings "$SIGN_KC"
security unlock-keychain -p "$SIGN_PASS" "$SIGN_KC"
security import "$P12" -k "$SIGN_KC" -P "$P12_PASS" \
  -T /usr/bin/codesign -T /usr/bin/security -T /usr/bin/productbuild -A
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$SIGN_PASS" "$SIGN_KC" >/dev/null
security list-keychains -d user -s "$SIGN_KC" "$LOGIN_KC"

# Lock the login keychain back and verify the dedicated keychain unlocks via the persistent helper.
security lock-keychain "$LOGIN_KC" || true
rm -f "$P12" "$TMPDIR_BOOT/sign.pass"

printf '%s\n' "$SIGN_PASS" | /usr/local/bin/mac-signing-unlock-remote --verify
MAC

ssh -t "$HOST" "bash $remote/bootstrap.sh '$remote'"

echo "==> 4/4 Verifying cross-SSH signing works WITHOUT any password..."
ssh "$HOST" 'mac-sign-exec /usr/bin/security find-identity -v -p codesigning ~/Library/Keychains/ios-signing.keychain-db'

COPIED=""
if command -v wl-copy >/dev/null 2>&1; then
  if printf '%s' "$SIGN_PASS" | wl-copy; then COPIED=" (also copied to clipboard via wl-copy)"; fi
elif command -v xclip >/dev/null 2>&1; then
  if printf '%s' "$SIGN_PASS" | xclip -selection clipboard; then COPIED=" (also copied to clipboard via xclip)"; fi
fi

cat <<EOF

====================================================================
DONE! Dedicated signing keychain is live and unlocked on $HOST.

Save this ONE value into Infisical (project: lucina, env: prod, path: /):
  Name:  MACAARHUS_SIGNING_KEYCHAIN_KEY
  Value: $SIGN_PASS$COPIED

(If a Lucina secret_request card is waiting on your phone/web app,
just tap it and paste that value — never paste it into a chat.)

After saving it once in Infisical, any agent can unlock $HOST
after a reboot with zero human prompts via Lucina secret_run:
  /home/nez/.local/bin/mac-signing-unlock --host=MacAarhus --verify
====================================================================
EOF
