# AnyMatter

Local-first, read-only AI inbox intelligence companion for macOS. A floating HUD
that surfaces intelligence over the email client you already use — not an email
client (no compose, no send), not an extension, not cloud. All inference runs
locally on Apple Silicon via [SwiftLM](https://github.com/SharpAI/SwiftLM) (MLX).

## Status

Early spike: a regular windowed macOS app (main + settings windows, tray
toggle, floating overlay HUD) with local SwiftLM sidecar inference working
end-to-end.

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
