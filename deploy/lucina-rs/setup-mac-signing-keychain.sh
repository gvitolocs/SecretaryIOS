#!/usr/bin/env bash
# One-time interactive bootstrap to create ~/Library/Keychains/ios-signing.keychain-db on MacAarhus
# containing ONLY the Apple Development signing identity (zero generic/internet passwords), re-encrypted
# with its own dedicated 32-char random passphrase, unlocked in user/502's persistent launchd session,
# and verified end-to-end with real `codesign` across SSH connections.
#
# Run once from your Linux workstation (macos):
#   bash deploy/lucina-rs/setup-mac-signing-keychain.sh
set -euo pipefail

REPO="$(cd "$(dirname "$0")/../.." && pwd)"
HOST="${1:-MacAarhus}"

echo "==> 1/4 Installing /usr/local/bin/mac-signing-unlock-remote and /usr/local/bin/mac-sign-exec on $HOST..."
if [[ -f "$REPO/deploy/lucina-rs/mac-signing-unlock-remote.c" && -f "$REPO/deploy/lucina-rs/mac-sign-exec" ]]; then
  ssh "$HOST" 'sudo install -d -m 0755 /usr/local/bin'
  ssh "$HOST" 'd=$(mktemp -d); trap "rm -rf -- \"$d\"" EXIT; cat > "$d/u.c" && clang -O2 -Wall -Wextra -framework Security -framework CoreFoundation -o "$d/u" "$d/u.c" && sudo install -o root -g wheel -m 0755 "$d/u" /usr/local/bin/mac-signing-unlock-remote' < "$REPO/deploy/lucina-rs/mac-signing-unlock-remote.c"
  ssh "$HOST" 'sudo tee /usr/local/bin/mac-sign-exec >/dev/null && sudo chown root:wheel /usr/local/bin/mac-sign-exec && sudo chmod 0755 /usr/local/bin/mac-sign-exec' < "$REPO/deploy/lucina-rs/mac-sign-exec"
else
  ssh "$HOST" 'test -x /usr/local/bin/mac-signing-unlock-remote && test -x /usr/local/bin/mac-sign-exec'
fi

echo "==> 2/4 Generating a dedicated 32-character passphrase for ios-signing.keychain-db..."
SIGN_PASS="$(openssl rand -base64 24 | tr '+/' '-_' | tr -d '=')"

echo "==> 3/4 Cloning & scrubbing login.keychain-db into dedicated ios-signing.keychain-db (headless)..."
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
rm -f "$TMPDIR_BOOT/sign.pass"

IFS= read -rs -p "MacAarhus login.keychain-db password (used once locally, never saved): " LOGIN_PASS
echo

# Clone login.keychain-db to a temp copy first so login.keychain-db is never modified.
TMP_KC="$TMPDIR_BOOT/ios-signing.keychain-db"
cp -p "$LOGIN_KC" "$TMP_KC"
chmod 600 "$TMP_KC"

if ! security unlock-keychain -p "$LOGIN_PASS" "$TMP_KC" >/dev/null 2>&1; then
  LOGIN_PASS=""
  rm -f "$TMP_KC"
  echo "ERROR: Could not unlock keychain with that password. Check your MacAarhus login password and retry." >&2
  exit 1
fi

# Purge ALL generic and internet passwords from the clone so ONLY signing keys & Apple certs remain.
security dump-keychain "$TMP_KC" | sed -n 's/^[[:space:]]*"svce"<blob>="\(.*\)"$/\1/p' | sort -u | while IFS= read -r svc; do
  [[ -n "$svc" ]] && security delete-generic-password -s "$svc" "$TMP_KC" >/dev/null 2>&1 || true
done
security dump-keychain "$TMP_KC" | sed -n 's/^[[:space:]]*"srvr"<blob>="\(.*\)"$/\1/p' | sort -u | while IFS= read -r srvr; do
  [[ -n "$srvr" ]] && security delete-internet-password -s "$srvr" "$TMP_KC" >/dev/null 2>&1 || true
done

# Re-encrypt the dedicated signing keychain with the new random 32-char passphrase.
security set-keychain-password -o "$LOGIN_PASS" -p "$SIGN_PASS" "$TMP_KC"
LOGIN_PASS=""
unset LOGIN_PASS

security set-keychain-settings "$TMP_KC"
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$SIGN_PASS" "$TMP_KC" >/dev/null

mv -f "$TMP_KC" "$SIGN_KC"
security list-keychains -d user -s "$SIGN_KC" "$LOGIN_KC"
security lock-keychain "$LOGIN_KC" >/dev/null 2>&1 || true

# Unlock in user/502's persistent launchd session via native SecKeychainUnlock + verify real codesign!
printf '%s\n' "$SIGN_PASS" | /usr/local/bin/mac-signing-unlock-remote --verify
MAC

ssh -t "$HOST" "bash $remote/bootstrap.sh '$remote'"

echo "==> 4/4 Verifying cross-SSH signing works WITHOUT any password..."
ssh "$HOST" '/usr/local/bin/mac-sign-exec /usr/bin/security find-identity -v -p codesigning ~/Library/Keychains/ios-signing.keychain-db'

COPIED=""
if command -v wl-copy >/dev/null 2>&1; then
  if printf '%s' "$SIGN_PASS" | wl-copy; then COPIED=" (also copied to clipboard via wl-copy)"; fi
elif command -v xclip >/dev/null 2>&1; then
  if printf '%s' "$SIGN_PASS" | xclip -selection clipboard; then COPIED=" (also copied to clipboard via xclip)"; fi
fi

cat <<EOF

====================================================================
DONE! Dedicated signing keychain is live, unlocked, and verified on $HOST.

Save this ONE value into Infisical (project: lucina, env: prod, path: /):
  Name:  MACAARHUS_SIGNING_KEYCHAIN_KEY
  Value: $SIGN_PASS$COPIED

Tap the waiting "MacAarhus iOS Signing Keychain Passphrase" card on
your phone/Lucina chat and paste that value (never paste it into chat).
====================================================================
EOF
