#!/bin/zsh
# Full local verification bar (entry: `deno task check-local`): fmt +
# clippy + cargo test + root frontend (tsc, lint, vitest) + GUI frontend
# (tsc, lint, vitest) + the smoke suite. Deno's task
# shell doesn't support if-control-flow, so the chain lives here
# instead of package.json. Smoke's exit 2 (SKIP — preconditions
# missing) is tolerated; every other failure fails the check.
cd "${0:A:h:h}" || exit 1

cargo fmt --manifest-path src-tauri/Cargo.toml --all --check || exit 1
cargo clippy --manifest-path src-tauri/Cargo.toml --workspace --all-targets -- -D warnings || exit 1
cargo test --manifest-path src-tauri/Cargo.toml --workspace || exit 1
./node_modules/.bin/tsc || exit 1
deno task lint || exit 1
pushd anymatter_eval/gui >/dev/null || exit 1
./node_modules/.bin/tsc || exit 1
./node_modules/.bin/eslint . || exit 1
deno task test || exit 1
popd >/dev/null || exit 1
deno task test || exit 1
deno task smoke
rc=$?
if [ $rc -eq 2 ]; then
    print -u2 "check-local: smoke skipped (preconditions missing)"
    exit 0
fi
exit $rc
