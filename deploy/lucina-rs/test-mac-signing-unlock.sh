#!/bin/sh
# Unit tests for deploy/lucina-rs/mac-signing-unlock (POSIX sh; no real ssh or keychain required).
set -eu

ROOT="$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)"
HELPER="$ROOT/deploy/lucina-rs/mac-signing-unlock"
DUMMY_VAL="dummy-test-passphrase-never-printed"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

cat > "$TMP/fake-ssh" <<'EOF'
#!/bin/sh
set -eu
printf '%s\n' "$*" > "$FAKE_SSH_LOG/argv"
env | grep -E '^LUCINA_SECRET=' > "$FAKE_SSH_LOG/env" || true
cat > "$FAKE_SSH_LOG/stdin"
printf '{"host":"MacAarhus","identity":"Apple Development: Test","keychain":"ios-signing.keychain-db","ok":true,"unlocked":true,"verified":true}\n'
EOF
chmod +x "$TMP/fake-ssh"

export FAKE_SSH_LOG="$TMP"
export MAC_SIGNING_SSH_BIN="$TMP/fake-ssh"

fail() {
  printf 'FAIL: %s\n' "$1" >&2
  exit 1
}

contains() {
  case "$1" in
    *"$2"*) return 0 ;;
    *) return 1 ;;
  esac
}

# 1. Unlock passes secret ONLY on stdin, never in argv/env/stdout/stderr
OUT="$(LUCINA_SECRET="$DUMMY_VAL" "$HELPER" --host=MacAarhus --verify 2>&1)"
contains "$OUT" '"ok":true' || fail "expected ok:true, got: $OUT"
contains "$OUT" '"verified":true' || fail "expected verified:true, got: $OUT"
contains "$OUT" "$DUMMY_VAL" && fail "secret leaked into output"
[ "$(cat "$TMP/stdin")" = "$DUMMY_VAL" ] || fail "secret missing from stdin"
[ ! -s "$TMP/env" ] || fail "LUCINA_SECRET leaked into ssh env"
ARGV_LOG="$(cat "$TMP/argv")"
contains "$ARGV_LOG" "$DUMMY_VAL" && fail "secret leaked into ssh argv"
contains "$ARGV_LOG" "/usr/local/bin/mac-signing-unlock-remote --verify" || fail "unexpected remote argv: $ARGV_LOG"

# 2. Rejects unsupported host and shell injection
set +e
OUT="$(LUCINA_SECRET="$DUMMY_VAL" "$HELPER" --host=evil.example 2>&1)"
RC=$?
set -e
[ "$RC" -eq 2 ] || fail "expected rc=2 for bad host, got $RC"
contains "$OUT" '"error":"bad_args"' || fail "expected bad_args for bad host, got: $OUT"
contains "$OUT" "$DUMMY_VAL" && fail "secret leaked on bad host error"

set +e
OUT="$(LUCINA_SECRET="$DUMMY_VAL" "$HELPER" "--host=MacAarhus;id" 2>&1)"
RC=$?
set -e
[ "$RC" -eq 2 ] || fail "expected rc=2 for injected host, got $RC"
contains "$OUT" '"error":"bad_args"' || fail "expected bad_args for injected host, got: $OUT"
contains "$OUT" "$DUMMY_VAL" && fail "secret leaked on injection error"

# 3. Requires LUCINA_SECRET unless --status
set +e
OUT="$("$HELPER" --host=MacAarhus 2>&1)"
RC=$?
set -e
[ "$RC" -eq 2 ] || fail "expected rc=2 for missing secret, got $RC"
contains "$OUT" '"error":"no_value"' || fail "expected no_value, got: $OUT"

OUT="$("$HELPER" --status 2>&1)"
contains "$OUT" '"ok":true' || fail "expected ok:true for --status, got: $OUT"

echo "test-mac-signing-unlock: all assertions passed"
