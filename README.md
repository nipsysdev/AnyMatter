# AnyMatter

Local-first email collaboration with AI knowledge-base extraction for macOS.
AnyMatter reads your mail locally, builds a knowledge base — matters, entities,
relationships, action items — and answers questions about it through an
ask-only UI. It never composes, sends, or replies. All inference runs locally
on Apple Silicon via [SwiftLM](https://github.com/SharpAI/SwiftLM) (MLX) — no
cloud, no telemetry. Open-source core, MIT.

## Status

Early stage: a windowed macOS app (main + settings windows, tray menu)
with local SwiftLM sidecar inference working
end-to-end — mail mirroring, briefing, grounded ask, and fact extraction all
run locally. The knowledge-base pipeline and a synthetic eval harness are
the active build tracks.

## Prerequisites

- macOS on Apple Silicon
- [Deno](https://deno.land) and Rust (versions pinned in `mise.toml`)

## Development

```sh
deno task tauri dev
```

The bundled SwiftLM sidecar + `mlx.metallib` (~194 MB) are **not committed**;
they are fetched, sha256-verified, and staged into `src-tauri/resources/` by
`scripts/build-swift.sh` (wired into `beforeBuildCommand`, or run manually via
`deno task build:swift`).

Build a release bundle:

```sh
deno task tauri build
```

### Scratch data dir

Set `ANYMATTER_DATA_DIR` to an absolute path to run the app against a scratch
archive instead of the real one — testing ingest or imports without touching
`~/Library/Application Support/dev.xav.anymatter`. The store, the consent flag,
and the model cache all follow it. Unset, the app uses its default data
dir; an empty or relative value is rejected on stderr and the default is
used.

```sh
ANYMATTER_DATA_DIR="$HOME/tmp/anymatter-scratch" deno task tauri dev
```

### Debug builds and Full Disk Access

macOS keys privacy grants like Full Disk Access to the binary's code signature.
Debug builds come out ad-hoc signed, and that signature changes on every
rebuild — so the grant is lost each time you rebuild. `deno task dev:sign`
creates a stable self-signed "AnyMatter Dev" signing identity in the login
keychain (one time) and re-signs `src-tauri/target/debug/anymatter` with it;
run it after each build and the grant survives rebuilds. One-time manual steps:
if the keychain blocks the signing step, approve the codesign prompt (Always
Allow); if the identity reports untrusted, set the "AnyMatter Dev" certificate
to Always Trust for Code Signing in Keychain Access. Then add the re-signed
binary to System Settings → Privacy & Security → Full Disk Access (press +,
select the file, enter your password).
