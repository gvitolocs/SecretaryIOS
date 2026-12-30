#!/usr/bin/env bash
# Unit tests for deploy/lucina-rs/mac-signing-unlock (no real ssh or keychain required).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
HELPER="$ROOT/deploy/lucina-rs/mac-signing-unlock"
DUMMY_VAL="dummy-test-passphrase-never-printed"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

cat > "$TMP/fake-ssh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" > "$FAKE_SSH_LOG/argv"
env | grep -E '^LUCINA_SECRET=' > "$FAKE_SSH_LOG/env" || true
cat > "$FAKE_SSH_LOG/stdin"
printf '{"host":"MacAarhus","identity":"Apple Development: Test","keychain":"ios-signing.keychain-db","ok":true,"unlocked":true,"verified":true}\n'
EOF
chmod +x "$TMP/fake-ssh"

export FAKE_SSH_LOG="$TMP"
export MAC_SIGNING_SSH_BIN="$TMP/fake-ssh"

# 1. Unlock passes secret ONLY on stdin, never in argv/env/stdout/stderr
OUT="$(LUCINA_SECRET="$DUMMY_VAL" "$HELPER" --host=MacAarhus --verify 2>&1)"
[[ "$OUT" == *'"ok":true'* && "$OUT" == *'"verified":true'* ]]
[[ "$OUT" != *"$DUMMY_VAL"* ]]
[[ "$(cat "$TMP/stdin")" == "$DUMMY_VAL" ]]
[[ ! -s "$TMP/env" ]]
[[ "$(cat "$TMP/argv")" != *"$DUMMY_VAL"* ]]
[[ "$(cat "$TMP/argv")" == *"/usr/local/bin/mac-signing-unlock-remote --verify"* ]]

# 2. Rejects unsupported host and shell injection
set +e
OUT="$(LUCINA_SECRET="$DUMMY_VAL" "$HELPER" --host=evil.example 2>&1)"
RC=$?
set -e
[[ "$RC" -eq 2 && "$OUT" == *'"error":"bad_args"'* && "$OUT" != *"$DUMMY_VAL"* ]]

set +e
OUT="$(LUCINA_SECRET="$DUMMY_VAL" "$HELPER" "--host=MacAarhus;id" 2>&1)"
RC=$?
set -e
[[ "$RC" -eq 2 && "$OUT" == *'"error":"bad_args"'* && "$OUT" != *"$DUMMY_VAL"* ]]

# 3. Requires LUCINA_SECRET unless --status
set +e
OUT="$("$HELPER" --host=MacAarhus 2>&1)"
RC=$?
set -e
[[ "$RC" -eq 2 && "$OUT" == *'"error":"no_value"'* ]]

OUT="$("$HELPER" --status 2>&1)"
[[ "$OUT" == *'"ok":true'* ]]

echo "test-mac-signing-unlock: all assertions passed"
