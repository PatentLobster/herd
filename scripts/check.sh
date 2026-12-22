#!/usr/bin/env bash
# Run the checks a pull request to herd must pass, from any folder of the repository.
#
#   scripts/check.sh           everything (needs Rust, Bun and Chrome)
#   scripts/check.sh --quick   Rust, and the board's unit tests, bundle and types (no Chrome)
#
# Nothing here touches a real herdr, ~/.herd or ports 4848 and 4849: the Rust tests use a fake
# herdr and temporary homes under target/, and the board's checks pick free ports.
set -euo pipefail

quick=0
for arg in "$@"; do
    case "$arg" in
        --quick) quick=1 ;;
        *) echo "usage: scripts/check.sh [--quick]" >&2; exit 2 ;;
    esac
done

cd "$(dirname "$0")/.."
# Inside a herdr pane these point at the live herdr session; no check may see them.
unset HERDR_SOCKET_PATH HERDR_PANE_ID HERDR_SESSION HERDR_ENV HERD_SESSION HERD_HOME
# The end-to-end run starts target/debug/herd, and herd's test sockets live under target/, so
# the build goes to this repository's own target/ (keep the checkout's path short).
export CARGO_TARGET_DIR="$PWD/target"

step() { printf '\n==> %s\n' "$*"; }

# Words that must never be in the repository (a company name, a home or folder name), kept in
# your environment rather than here: HERD_PRIVATE_WORDS="word,another word". Case is ignored.
if [ -n "${HERD_PRIVATE_WORDS:-}" ]; then
    step "Repository: none of HERD_PRIVATE_WORDS in a tracked file"
    IFS=, read -ra words <<<"$HERD_PRIVATE_WORDS"
    patterns=()
    for w in "${words[@]}"; do
        [ -n "$w" ] && patterns+=(-e "$w")
    done
    if [ "${#patterns[@]}" -gt 0 ] && git grep -IilF "${patterns[@]}"; then
        echo "The files above hold one of HERD_PRIVATE_WORDS." >&2
        exit 1
    fi
fi

# The pinned Rust (rust-toolchain.toml). rustup follows it; a rustc without rustup, such as
# Homebrew's, doesn't, and another version may format or lint differently from the checks a
# pull request runs. Warn, don't stop.
pinned=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)
have=$(rustc --version 2>/dev/null | awk '{print $2}' || true)
if [ -n "$pinned" ] && [ "$have" != "$pinned" ]; then
    printf '\nwarning: rustc is %s, but rust-toolchain.toml pins %s: fmt and clippy may disagree with the pinned version\n' "${have:-missing}" "$pinned" >&2
fi

step "Rust: format"
cargo fmt --all --check
step "Rust: clippy"
cargo clippy --workspace --all-targets -- -D warnings
step "Rust: tests"
cargo test --workspace

step "Board: install its packages"
(cd crates/herdd/web/v2 && bun install --frozen-lockfile >/dev/null)
step "Board, Pi extension, herdr plugin and examples: unit tests"
bun test crates/herdd/web/ extensions/pi extensions/herdr examples/
step "Board: the bundle is a fresh build of its source, and the types check"
(
    cd crates/herdd/web/v2
    bun build.ts --check
    node_modules/.bin/tsc --noEmit
)

if [ "$quick" = 1 ]; then
    printf '\nQuick checks passed (browser checks and the end-to-end run skipped).\n'
    exit 0
fi

step "Board: browser checks against the dev server"
for c in v2-check v2-check-work v2-check-attention v2-check-shell v2-check-setup; do
    bun --no-env-file "crates/herdd/web/dev/$c.ts" "target/shots/$c"
done

step "Board: end-to-end run (herd daemon, fake herdr, headless Chrome)"
cargo build -p herd -p artifacts -p herd-testkit --bins --examples
bun --no-env-file crates/herdd/web/e2e/run.ts target/shots/e2e

printf '\nAll checks passed.\n'
