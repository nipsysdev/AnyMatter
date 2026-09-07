# AnyMatter

Local-first email collaboration with AI knowledge-base extraction for macOS.
AnyMatter reads your mail locally, builds a knowledge base — matters, entities,
relationships, action items — and answers questions about it through an
ask-only UI. It never composes, sends, or replies. All inference runs locally
on Apple Silicon via [SwiftLM](https://github.com/SharpAI/SwiftLM) (MLX) — no
cloud, no telemetry. Open-source core, AGPL-3.0.

## Status

Early stage: a windowed macOS app (main + settings windows, tray menu,
floating overlay rail) with local SwiftLM sidecar inference working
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
