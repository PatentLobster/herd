#!/bin/sh
# herd's herdr plugin: herdr-plugin.toml runs every action and the sidebar pane through this
# script. It finds Bun and herd, then runs herd.ts with the mode it was given.
#
# herdr starts plugin commands with its own environment, which may not hold the folders Bun
# and herd are installed in, so the usual ones are added after yours.
PATH="$PATH:$HOME/.local/bin:$HOME/.bun/bin:/opt/homebrew/bin:/usr/local/bin"
export PATH
here=$(cd "$(dirname "$0")" && pwd)
if ! command -v bun >/dev/null 2>&1; then
    echo "herd: Bun is not installed, or not in any folder on PATH (https://bun.sh)" >&2
    # A pane whose command ends at once closes with its reason: leave it up to be read.
    [ "${1:-}" = pane ] && sleep 10
    exit 1
fi
exec bun "$here/herd.ts" "$@"
