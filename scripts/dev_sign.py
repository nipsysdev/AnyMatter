"""Re-sign the debug binary with a stable self-signed code-signing identity.

macOS ties Full Disk Access to the app signature's designated requirement,
and cargo gives dev builds a throwaway ad-hoc signature that changes on
every rebuild — so the FDA grant dies with each rebuild. This script mints
a self-signed "AnyMatter Dev" identity once (openssl + security import, no
Apple Developer account) and re-signs the debug binary with it after each
build, keeping the grant alive across rebuilds.
"""

import base64
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

IDENTITY = "AnyMatter Dev"
FALLBACK_KEYCHAIN = Path.home() / "Library" / "Keychains" / "login.keychain-db"
DEBUG_BINARY = Path(__file__).resolve().parents[1] / "src-tauri" / "target" / "debug" / "anymatter"
# `security import` can return before the keychain finishes indexing the
# identity; the import itself can block indefinitely on a keychain-unlock
# prompt. Both waits are bounded so an unattended run fails loudly.
IDENTITY_WAIT_SECONDS = 60
IMPORT_WAIT_SECONDS = 120
CODESIGN_BIN = shutil.which("codesign") or "/usr/bin/codesign"

# A full identity line only: 40-hex SHA-1 followed by the exact quoted name.
# The quoted name may be followed by a trust-status annotation
# (an imported-but-not-yet-trusted identity prints `(CSSMERR_TP_NOT_TRUSTED)`),
# which the non-verbose list includes so a rerun never mints a duplicate
# certificate.
IDENTITY_LINE = re.compile(
    r'^\s*\d+\) [0-9A-Fa-f]{40} "' + re.escape(IDENTITY) + r'"(\s|$)',
    re.MULTILINE,
)

OPENSSL_CONFIG_TEMPLATE = """[req]
distinguished_name = dn
x509_extensions = v3_req
prompt = no

[dn]
CN = {identity}

[v3_req]
keyUsage = critical, digitalSignature
extendedKeyUsage = codeSigning
subjectKeyIdentifier = hash
"""


def fail(message):
    print(message, file=sys.stderr)
    raise SystemExit(1)


def have_identity():
    listed = subprocess.run(
        ["security", "find-identity", "-p", "codesigning"],
        capture_output=True,
        text=True,
    )
    if listed.returncode != 0:
        return False
    return IDENTITY_LINE.search(listed.stdout) is not None


def default_keychain():
    listed = subprocess.run(
        ["security", "default-keychain", "-d", "user"],
        capture_output=True,
        text=True,
    )
    if listed.returncode == 0 and listed.stdout.strip():
        # Strip only the surrounding quotes and outer whitespace; a full
        # whitespace strip would mangle a keychain path containing spaces.
        return listed.stdout.strip().strip('"')
    return str(FALLBACK_KEYCHAIN)


def create_identity(keychain):
    scratch = Path(tempfile.mkdtemp(
        prefix="anymatter-dev-sign.",
        dir=os.environ.get("TMPDIR") or "/tmp",
    ))
    scratch.chmod(0o700)
    try:
        (scratch / "openssl.cnf").write_text(
            OPENSSL_CONFIG_TEMPLATE.format(identity=IDENTITY)
        )
        subprocess.run([
            "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
            "-days", "3650",
            "-keyout", str(scratch / "key.pem"),
            "-out", str(scratch / "cert.pem"),
            "-config", str(scratch / "openssl.cnf"),
        ], check=True)
        (scratch / "key.pem").chmod(0o600)
        # One-time import password: random, used only between export and
        # import inside this run — an empty one trips the p12 MAC check.
        # Passed on argv, so it is visible in the process list to same-user
        # processes for the instant of the import; accepted because the p12
        # is throwaway — deleted with the scratch dir right after the
        # import — and this is a single-user dev machine.
        import_pass = base64.b64encode(os.urandom(18)).decode()
        subprocess.run([
            "openssl", "pkcs12", "-export",
            "-inkey", str(scratch / "key.pem"),
            "-in", str(scratch / "cert.pem"),
            "-out", str(scratch / "identity.p12"),
            "-passout", f"pass:{import_pass}",
        ], check=True)
        # -T pre-approves codesign for the imported private key; without it,
        # every later signing run would prompt for keychain access.
        import_process = subprocess.Popen([
            "security", "import", str(scratch / "identity.p12"),
            "-k", keychain,
            "-P", import_pass,
            "-T", CODESIGN_BIN,
        ])
        import_waited = 0
        while import_process.poll() is None:
            if import_waited >= IMPORT_WAIT_SECONDS:
                # Kill before the scratch dir is deleted: an orphaned import
                # would keep owning the keychain prompt and could complete
                # after this run already reported failure. While it waits on
                # the unlock prompt nothing has entered the keychain, so the
                # kill is lossless.
                import_process.kill()
                fail(
                    f"error: the keychain import did not finish within"
                    f" {IMPORT_WAIT_SECONDS}s — a keychain prompt is waiting"
                    f" for you; approve it and rerun: deno task dev:sign"
                )
            time.sleep(1)
            import_waited += 1
        if import_process.returncode != 0:
            fail("error: importing the signing identity into the keychain failed")

        waited = 0
        while not have_identity():
            if waited >= IDENTITY_WAIT_SECONDS:
                fail(
                    f"error: '{IDENTITY}' did not appear in the keychain"
                    f" within {IDENTITY_WAIT_SECONDS}s of the import\n"
                    "a keychain prompt is likely waiting for you — approve it"
                    " by hand, then rerun: deno task dev:sign"
                )
            time.sleep(1)
            waited += 1
        print(f"created signing identity '{IDENTITY}'")
    finally:
        shutil.rmtree(scratch, ignore_errors=True)


def sign_and_verify(binary_path):
    if not os.access(binary_path, os.X_OK):
        fail(
            f"error: {binary_path} not found — build it first"
            " (deno task tauri dev builds the debug binary)"
        )
    try:
        subprocess.run(
            ["codesign", "--force", "--sign", IDENTITY, str(binary_path)],
            check=True,
        )
        # An invalid signature would otherwise only surface at first launch;
        # fail here instead.
        subprocess.run(
            ["codesign", "--verify", "--verbose=2", str(binary_path)],
            check=True,
        )
        subprocess.run(
            ["codesign", "-dv", "--verbose=2", str(binary_path)],
            check=True,
            stderr=subprocess.STDOUT,
        )
        print("--- designated requirement ---")
        subprocess.run(
            ["codesign", "-d", "-r-", str(binary_path)],
            check=True,
            stderr=subprocess.STDOUT,
        )
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode)


def main():
    keychain = default_keychain()
    if have_identity():
        print(f"signing identity '{IDENTITY}' already present")
    else:
        create_identity(keychain)
    sign_and_verify(DEBUG_BINARY)


if __name__ == "__main__":
    main()
