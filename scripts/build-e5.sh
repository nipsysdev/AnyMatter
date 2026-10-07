#!/usr/bin/env bash
# Stages the pinned multilingual-e5-small embedding model (intfloat, MIT)
# into src-tauri/resources/e5-small/ — dev-machine staging for `tauri dev`
# and offline work. Bundled builds ship no weights: the app downloads the
# same pinned set on first run into its app-data cache.
#
# This script is the pin source of truth: the fetch.rs drift-guard test
# parses the variable block below, so keep its VAR="value" format
# byte-compatible.
#
# Five files fetched from huggingface.co/intfloat/multilingual-e5-small with
# pinned sha256s. fastembed's user-defined loader also needs config.json on
# top of the tokenizer trio (it carries model_max_length and the pad token):
#   model.onnx               — f32 ONNX graph (~470MB)
#   tokenizer.json
#   tokenizer_config.json
#   special_tokens_map.json
#   config.json
#
# Idempotent: files already present with a matching hash are skipped.
# Run after a fresh clone:  deno task build:e5
set -euo pipefail

BASE_URL="https://huggingface.co/intfloat/multilingual-e5-small/resolve/main"
MODEL_SHA256="ca456c06b3a9505ddfd9131408916dd79290368331e7d76bb621f1cba6bc8665"
TOKENIZER_SHA256="0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39"
TOKENIZER_CONFIG_SHA256="a1d6bc8734a6f635dc158508bef000f8e2e5a759c7d92f984b2c86e5ff53425b"
SPECIAL_TOKENS_SHA256="d05497f1da52c5e09554c0cd874037a083e1dc1b9cfd48034d1c717f1afc07a7"
CONFIG_SHA256="69137736cab8b8903a07fe8afaafdda25aac55415a12a55d1bffa9f581abf959"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEST_DIR="$ROOT/src-tauri/resources/e5-small"

mkdir -p "$DEST_DIR"

fetch () { # fetch <remote-name> <dest-name> <sha256>
  local remote="$1" dest="$DEST_DIR/$2" sha="$3"
  if [[ -f "$dest" ]] && echo "$sha  $dest" | shasum -a 256 -c - >/dev/null 2>&1; then
    echo "[build-e5] $2 already present and verified, skipping."
    return
  fi
  echo "[build-e5] downloading $remote…"
  curl -fsSL --retry 3 -o "$dest" "$BASE_URL/$remote"
  echo "$sha  $dest" | shasum -a 256 -c -
  xattr -d com.apple.quarantine "$dest" 2>/dev/null || true
}

fetch "onnx/model.onnx" "model.onnx" "$MODEL_SHA256"
fetch "tokenizer.json" "tokenizer.json" "$TOKENIZER_SHA256"
fetch "tokenizer_config.json" "tokenizer_config.json" "$TOKENIZER_CONFIG_SHA256"
fetch "special_tokens_map.json" "special_tokens_map.json" "$SPECIAL_TOKENS_SHA256"
fetch "config.json" "config.json" "$CONFIG_SHA256"

echo "[build-e5] done -> $DEST_DIR"
