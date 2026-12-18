#!/usr/bin/env bash
# One-time creation of a self-signed "AnyMatter Dev" code-signing
# identity (login keychain, openssl + security import — no Apple
# Developer account), plus re-signing of the debug binary after each
# build. TCC keys Full Disk Access to the signature's designated
# requirement: the ad-hoc signature cargo produces changes on every
# rebuild, so the FDA grant dies with it. A stable identity keeps the
# grant across rebuilds as long as this runs after each build.
#
# Usage: deno task dev:sign   (after `cargo build -p anymatter`)
set -euo pipefail

cd "$(dirname "$0")/.."

IDENTITY="AnyMatter Dev"
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"
BIN="src-tauri/target/debug/anymatter"

have_identity() {
  # Non-verbose list includes imported-but-not-yet-trusted
  # identities, so a rerun never mints a duplicate certificate.
  security find-identity -p codesigning | grep -q "\"$IDENTITY\""
}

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
  import_pass="$(head -c 18 /dev/urandom | base64)"
  openssl pkcs12 -export \
    -inkey "$scratch/key.pem" -in "$scratch/cert.pem" \
    -out "$scratch/identity.p12" -passout "pass:$import_pass"
  security import "$scratch/identity.p12" -k "$KEYCHAIN" -P "$import_pass" -T /usr/bin/codesign
  # The identity lives in the keychain; the scratch key material is
  # deleted with the dir by the EXIT trap.

  sleep 20
  if ! have_identity; then
    echo "error: '$IDENTITY' did not appear in the keychain after import" >&2
    echo "a keychain prompt may be waiting — grant it by hand, then rerun: deno task dev:sign" >&2
    exit 1
  fi
  echo "created signing identity '$IDENTITY'"
fi

if [ ! -x "$BIN" ]; then
  echo "error: $BIN not found — build it first (mise x -- cargo build -p anymatter, in src-tauri)" >&2
  exit 1
fi
codesign --force --sign "$IDENTITY" "$BIN"
codesign -dv --verbose=2 "$BIN" 2>&1
echo "--- designated requirement ---"
codesign -d -r- "$BIN" 2>&1
