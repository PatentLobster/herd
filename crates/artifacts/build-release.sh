#!/bin/sh
# Build the release artifacts binary (<workspace>/target/release/artifacts, or under
# CARGO_TARGET_DIR) without the build machine's home folder in it.
#
# Panic locations of the dependencies carry absolute source paths (~/.cargo/registry/src/...),
# and `strip = true` does not remove them. The remap is passed here, not in a committed cargo
# config, because that file would have to hold the home folder itself. tests/safety.rs checks
# the binary when it exists.
set -eu
cd "$(dirname "$0")"
: "${HOME:?HOME must be set}"
flags="--remap-path-prefix=$HOME=/home/user"
if [ -n "${CARGO_HOME:-}" ]; then
    # The last matching remap wins, so a CARGO_HOME outside the home folder is covered too.
    flags="$flags --remap-path-prefix=$CARGO_HOME=/home/user/.cargo"
fi
RUSTFLAGS="${RUSTFLAGS:-} $flags" exec cargo build --release -p artifacts --bin artifacts "$@"
