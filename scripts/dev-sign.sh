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
# the identity; a bounded wait covers that lag without hanging forever
# on an unattended prompt.
IDENTITY_WAIT_SECONDS=60

have_identity() {
  # Non-verbose list includes imported-but-not-yet-trusted
  # identities, so a rerun never mints a duplicate certificate.
  security find-identity -p codesigning | grep -q "\"$IDENTITY\""
}

default_keychain() {
  local listed
  # `security` prints the path quoted; strip the quotes.
  if listed="$(security default-keychain -d user 2>/dev/null)" \
    && [ -n "$listed" ]; then
    printf '%s' "$(printf '%s' "$listed" | tr -d '"' | tr -d '[:space:]')"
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
  # import inside this run — an empty one trips the p12 MAC check. On
  # argv is accepted: throwaway p12 deleted right after the import,
  # nothing is logged.
  import_pass="$(head -c 18 /dev/urandom | base64)"
  openssl pkcs12 -export \
    -inkey "$scratch/key.pem" -in "$scratch/cert.pem" \
    -out "$scratch/identity.p12" -passout "pass:$import_pass"
  security import "$scratch/identity.p12" -k "$KEYCHAIN" -P "$import_pass" -T /usr/bin/codesign
  # The identity lives in the keychain; the scratch key material is
  # deleted with the dir by the EXIT trap.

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
  echo "error: $BIN not found — build it first (mise x -- cargo build -p anymatter, in src-tauri)" >&2
  exit 1
fi
codesign --force --sign "$IDENTITY" "$BIN"
# An invalid signature would otherwise only surface at first launch;
# fail here instead.
codesign --verify --verbose=2 "$BIN"
codesign -dv --verbose=2 "$BIN" 2>&1
echo "--- designated requirement ---"
codesign -d -r- "$BIN" 2>&1
