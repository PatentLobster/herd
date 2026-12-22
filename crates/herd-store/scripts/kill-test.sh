#!/bin/sh
# The long kill test of the store: a writer that acknowledges ids only after
# commit is killed with SIGKILL at random moments; no acknowledged id may be
# missing and no half transaction may be visible.
#
#   scripts/kill-test.sh          1000 cycles (a few minutes)
#   scripts/kill-test.sh 5000
#
# Everything happens in temporary directories that are removed afterwards.
set -eu
cd "$(dirname "$0")/.."
# A member of the herd workspace: the package is named, the build goes to the workspace target.
HERD_STORE_KILL_CYCLES="${1:-1000}" exec cargo test --release -p herd-store --test crash -- --ignored --nocapture
