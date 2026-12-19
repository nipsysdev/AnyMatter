#!/usr/bin/env bash
# One-time creation of a self-signed "AnyMatter Dev" code-signing
# identity (login keychain, openssl + security import — no Apple
# Developer account), plus re-signing of the debug binary after each
# build. TCC keys Full Disk Access to the signature's designated
# requirement: the ad-hoc signature cargo produces changes on every
# rebuild, so the FDA grant dies with it. A stable identity keeps the
# grant across rebuilds as long as this runs after each build.
set -euo pipefail

cd "$(dirname "$0")/.."

IDENTITY="AnyMatter Dev"
FALLBACK_KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"
BIN="src-tauri/target/debug/anymatter"
# `security import` can return before the keychain finishes indexing
# the identity; a bounded wait covers that lag.
IDENTITY_WAIT_SECONDS=60
# The import itself can block indefinitely on a keychain-unlock
# prompt; bound it so an unattended run fails loudly instead of
# hanging forever.
IMPORT_WAIT_SECONDS=120
# -T pre-approves codesign for the imported private key; without it,
# every later signing run would prompt for keychain access.
CODESIGN_BIN="$(command -v codesign || printf '%s' /usr/bin/codesign)"

have_identity() {
  # Non-verbose list includes imported-but-not-yet-trusted
  # identities, so a rerun never mints a duplicate certificate.
  local listed
  listed="$(security find-identity -p codesigning)" || return 1
  # Match a full identity line — a 40-hex SHA-1 followed by the exact
  # quoted name — so a certificate whose CN merely contains the string
  # cannot pass. The quoted name may be followed by a trust-status
  # annotation (an imported-but-not-yet-trusted identity prints
  # `(CSSMERR_TP_NOT_TRUSTED)`), which the non-verbose list includes so
  # a rerun never mints a duplicate certificate. The listing is
  # consumed fully before matching: under pipefail, grep -q closing the
  # pipe early can kill `security` with SIGPIPE and fail the check
  # while the identity exists.
  printf '%s\n' "$listed" \
    | grep -E "^[[:space:]]*[0-9]+\) [0-9A-Fa-f]{40} \"$IDENTITY\"([[:space:]]|$)" \
    > /dev/null
}

default_keychain() {
  local listed
  if listed="$(security default-keychain -d user 2>/dev/null)" \
    && [ -n "$listed" ]; then
    # Strip only the surrounding quotes and outer whitespace; a full
    # whitespace strip would mangle a keychain path containing spaces.
    printf '%s' "$(printf '%s' "$listed" \
      | sed -e 's/^[[:space:]]*"//' -e 's/"[[:space:]]*$//')"
  else
    printf '%s' "$FALLBACK_KEYCHAIN"
  fi
}

KEYCHAIN="$(default_keychain)"

if have_identity; then
  echo "signing identity '$IDENTITY' already present"
else
  scratch="$(mktemp -d "${TMPDIR:-/tmp}/anymatter-dev-sign.XXXXXX")"
  chmod 700 "$scratch"
  trap 'rm -rf "$scratch"' EXIT

  cat > "$scratch/openssl.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = v3_req
prompt = no

[dn]
CN = $IDENTITY

[v3_req]
keyUsage = critical, digitalSignature
extendedKeyUsage = codeSigning
subjectKeyIdentifier = hash
EOF
  openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
    -keyout "$scratch/key.pem" -out "$scratch/cert.pem" \
    -config "$scratch/openssl.cnf"
  chmod 600 "$scratch/key.pem"
  # One-time import password: random, used only between export and
  # import inside this run — an empty one trips the p12 MAC check.
  # Passed on argv, so it is visible in the process list to same-user
  # processes for the instant of the import; accepted because the p12
  # is throwaway — deleted with the scratch dir right after the
  # import — and this is a single-user dev machine.
  import_pass="$(head -c 18 /dev/urandom | base64)"
  openssl pkcs12 -export \
    -inkey "$scratch/key.pem" -in "$scratch/cert.pem" \
    -out "$scratch/identity.p12" -passout "pass:$import_pass"
  security import "$scratch/identity.p12" -k "$KEYCHAIN" -P "$import_pass" -T "$CODESIGN_BIN" &
  import_pid=$!
  import_waited=0
  while kill -0 "$import_pid" 2>/dev/null; do
    if [ "$import_waited" -ge "$IMPORT_WAIT_SECONDS" ]; then
      # Kill before the EXIT trap deletes the scratch dir: an orphaned
      # import would keep owning the keychain prompt and could complete
      # after this run already reported failure. While it waits on the
      # unlock prompt nothing has entered the keychain, so the kill is
      # lossless.
      kill "$import_pid" 2>/dev/null || true
      echo "error: the keychain import did not finish within ${IMPORT_WAIT_SECONDS}s — a keychain prompt is waiting for you; approve it and rerun: deno task dev:sign" >&2
      exit 1
    fi
    sleep 1
    import_waited=$((import_waited + 1))
  done
  if ! wait "$import_pid"; then
    echo "error: importing the signing identity into the keychain failed" >&2
    exit 1
  fi

  waited=0
  until have_identity; do
    if [ "$waited" -ge "$IDENTITY_WAIT_SECONDS" ]; then
      echo "error: '$IDENTITY' did not appear in the keychain within ${IDENTITY_WAIT_SECONDS}s of the import" >&2
      echo "a keychain prompt is likely waiting for you — approve it by hand, then rerun: deno task dev:sign" >&2
      exit 1
    fi
    sleep 1
    waited=$((waited + 1))
  done
  echo "created signing identity '$IDENTITY'"
fi

if [ ! -x "$BIN" ]; then
  echo "error: $BIN not found — build it first (deno task tauri dev builds the debug binary)" >&2
  exit 1
fi
codesign --force --sign "$IDENTITY" "$BIN"
# An invalid signature would otherwise only surface at first launch;
# fail here instead.
codesign --verify --verbose=2 "$BIN"
codesign -dv --verbose=2 "$BIN" 2>&1
echo "--- designated requirement ---"
codesign -d -r- "$BIN" 2>&1
