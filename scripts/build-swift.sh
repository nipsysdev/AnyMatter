#!/usr/bin/env bash
# Stages the pinned SwiftLM sidecar (native Swift MLX server) into
# src-tauri/resources/ for both `tauri dev` and bundled `.app` builds.
#
# Fetches the prebuilt macOS arm64 tarball from github.com/SharpAI/SwiftLM,
# verifies its sha256, and lays down two files:
#   src-tauri/resources/swiftlm        — the Mach-O sidecar executable
#   src-tauri/resources/mlx.metallib   — MLX Metal kernels (MUST sit next to the binary)
#
# Idempotent: skips if both artifacts are already present.
# Run after a fresh clone (and in CI before `tauri build`):  deno task build:swift
#
# Why: the sidecar (~64MB) + metallib (~130MB) are intentionally NOT committed
# (see .gitignore); this script makes the dependency reproducible + auditable.
# To move to a from-source build later, replace the body with an `xcodebuild`
# pipeline (SwiftPM alone cannot compile the MLX Metal shaders — see the
# swiftlm-native-mlx-sidecar skill).
set -euo pipefail

SWIFTLM_TAG="b684"
SWIFTLM_TARBALL="SwiftLM-b684-macos-arm64.tar.gz"
SWIFTLM_SHA256="d40ab79818843b48e579f52ad5e4ca74590a80c5135c49a9899395a6b2dc569f"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEST_DIR="$ROOT/src-tauri/resources"
BIN_DEST="$DEST_DIR/swiftlm"
METALLIB_DEST="$DEST_DIR/mlx.metallib"

mkdir -p "$DEST_DIR"

if [[ -x "$BIN_DEST" && -f "$METALLIB_DEST" ]]; then
  echo "[build-swift] $BIN_DEST + mlx.metallib already present, skipping."
  exit 0
fi

URL="https://github.com/SharpAI/SwiftLM/releases/download/${SWIFTLM_TAG}/${SWIFTLM_TARBALL}"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

echo "[build-swift] downloading SwiftLM ${SWIFTLM_TAG} (macos-arm64)…"
curl -fsSL -o "$TMP/swiftlm.tar.gz" "$URL"

echo "[build-swift] verifying sha256…"
echo "${SWIFTLM_SHA256}  $TMP/swiftlm.tar.gz" | shasum -a 256 -c -

echo "[build-swift] extracting…"
# The tarball lays out SwiftLM, mlx.metallib, README.md, LICENSE in one dir.
tar -xzf "$TMP/swiftlm.tar.gz" -C "$TMP"

if [[ ! -f "$TMP/SwiftLM" ]]; then
  echo "[build-swift] ERROR: SwiftLM binary not found in tarball" >&2
  exit 1
fi
if [[ ! -f "$TMP/mlx.metallib" ]]; then
  # MLX aborts at first model load if the metallib is missing — fail the build
  # hard rather than ship a broken sidecar.
  echo "[build-swift] ERROR: mlx.metallib not found in tarball" >&2
  exit 1
fi

cp "$TMP/SwiftLM" "$BIN_DEST"
chmod +x "$BIN_DEST"
cp "$TMP/mlx.metallib" "$METALLIB_DEST"

# Drop the macOS launch-services quarantine xattr (downloaded via curl).
xattr -d com.apple.quarantine "$BIN_DEST" "$METALLIB_DEST" 2>/dev/null || true

echo "[build-swift] done -> $BIN_DEST (+ $METALLIB_DEST)"
