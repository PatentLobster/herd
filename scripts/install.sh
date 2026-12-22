#!/usr/bin/env bash
# Build herd, wt and artifacts in release mode and install them for this user on macOS.
#
#   scripts/install.sh               build, install, then start or restart herd
#   scripts/install.sh --no-restart  build and install only
#
# What it does:
#   1. Builds release binaries with the home folder remapped, so no home path is baked in
#      (panic locations of dependencies carry ~/.cargo paths otherwise), and refuses to
#      install a binary that still holds one.
#   2. Copies them to ~/.local/share/herd/bin/, keeping the copy it replaces as
#      <name>.previous. Each file is replaced in one rename, so a running herd is not hurt.
#   3. Links ~/.local/bin/<name> to them when nothing is there yet. An existing file or link
#      is left alone and reported.
#   4. Writes the launchd job ~/Library/LaunchAgents/local.herd.plist when it is missing: it
#      runs `herd daemon` at login, restarts it if it crashes, and logs to ~/.herd/log/herdd.log.
#   5. Starts the job, or restarts it when it is already loaded.
#
# Roll back to the previous build:
#   cp -p ~/.local/share/herd/bin/herd.previous ~/.local/share/herd/bin/herd
#   launchctl kickstart -k gui/$(id -u)/local.herd
set -euo pipefail

restart=1
for arg in "$@"; do
    case "$arg" in
        --no-restart) restart=0 ;;
        *) echo "usage: scripts/install.sh [--no-restart]" >&2; exit 2 ;;
    esac
done

: "${HOME:?HOME must be set}"
[ "$(uname -s)" = Darwin ] || { echo "install.sh installs a launchd job, so it runs on macOS only" >&2; exit 2; }
cd "$(dirname "$0")/.."

bins=(herd wt artifacts)
dest="$HOME/.local/share/herd/bin"
links="$HOME/.local/bin"
label="local.herd"
plist="$HOME/Library/LaunchAgents/$label.plist"
target="${CARGO_TARGET_DIR:-$PWD/target}"

# 1. Build. The last matching remap wins, so a CARGO_HOME outside the home folder is covered too.
flags="--remap-path-prefix=$HOME=/home/user"
if [ -n "${CARGO_HOME:-}" ]; then
    flags="$flags --remap-path-prefix=$CARGO_HOME=/home/user/.cargo"
fi
echo "Building ${bins[*]} (release)..."
RUSTFLAGS="${RUSTFLAGS:-} $flags" cargo build --release --locked -p herd -p wt -p artifacts \
    --bin herd --bin wt --bin artifacts
for b in "${bins[@]}"; do
    if LC_ALL=C grep -q -F "$HOME" "$target/release/$b"; then
        echo "$target/release/$b still holds your home folder's path; not installing it" >&2
        exit 1
    fi
done

# 2. Install, keeping the previous copies.
mkdir -p "$dest" "$links" "$HOME/.herd/log"
for b in "${bins[@]}"; do
    if [ -f "$dest/$b" ]; then
        cp -p "$dest/$b" "$dest/$b.previous"
    fi
    cp "$target/release/$b" "$dest/$b.new"
    mv -f "$dest/$b.new" "$dest/$b"
    echo "Installed $dest/$b"
done

# 3. Links on the PATH.
for b in "${bins[@]}"; do
    if [ -e "$links/$b" ] || [ -L "$links/$b" ]; then
        if [ "$(readlink "$links/$b" 2>/dev/null || true)" != "$dest/$b" ]; then
            echo "Left $links/$b alone: it is not a link to $dest/$b"
        fi
    else
        ln -s "$dest/$b" "$links/$b"
        echo "Linked $links/$b"
    fi
done
case ":$PATH:" in
    *":$links:"*) ;;
    *) echo "Add $links to your PATH to run herd, wt and artifacts by name." ;;
esac

# 4. The launchd job.
if [ ! -f "$plist" ]; then
    mkdir -p "$(dirname "$plist")"
    cat > "$plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$label</string>
  <key>ProgramArguments</key>
  <array>
    <string>$dest/herd</string>
    <string>daemon</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>$links:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
    <key>HOME</key><string>$HOME</string>
  </dict>
  <key>WorkingDirectory</key><string>$HOME</string>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key><false/>
  </dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>StandardOutPath</key><string>$HOME/.herd/log/herdd.log</string>
  <key>StandardErrorPath</key><string>$HOME/.herd/log/herdd.log</string>
</dict>
</plist>
EOF
    echo "Wrote $plist"
fi

# 5. Start or restart herd.
if [ "$restart" = 0 ]; then
    echo "Not restarting herd (--no-restart). To restart: launchctl kickstart -k gui/$(id -u)/$label"
    exit 0
fi
if launchctl print "gui/$(id -u)/$label" >/dev/null 2>&1; then
    launchctl kickstart -k "gui/$(id -u)/$label"
    echo "Restarted herd ($label)."
else
    launchctl bootstrap "gui/$(id -u)" "$plist"
    echo "Started herd ($label)."
fi
echo "Logs: ~/.herd/log/herdd.log. Sign in to the board with: herd web open"
