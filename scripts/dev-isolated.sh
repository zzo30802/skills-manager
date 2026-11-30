#!/usr/bin/env bash
# Run the dev app, Rust tests or the CLI against a throwaway HOME, so a dev
# build never reads or writes the real ~/.skills-manager or the agents' skill
# folders (~/.claude/skills, ~/.codex/skills, ...).
#
#   scripts/dev-isolated.sh app            # npm run tauri:dev
#   scripts/dev-isolated.sh test [args]    # cargo test in src-tauri
#   scripts/dev-isolated.sh cli  [args]    # skills-manager-cli
#   scripts/dev-isolated.sh path           # print the fake HOME
#
# SM_DEV_HOME overrides the fake HOME (default ~/sm-dev-home: outside the
# real ~/.skills-manager and agent folders, but easy to reach from Finder).
# macOS / Linux only.
set -euo pipefail

REAL_HOME="$HOME"
DEV_HOME="${SM_DEV_HOME:-$REAL_HOME/sm-dev-home}"

if [ "$DEV_HOME" = "$REAL_HOME" ] || [ -z "$DEV_HOME" ]; then
  echo "dev-isolated: SM_DEV_HOME must not be your real home" >&2
  exit 1
fi

# Toolchains and caches stay where they are installed.
export CARGO_HOME="${CARGO_HOME:-$REAL_HOME/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$REAL_HOME/.rustup}"
export npm_config_cache="${npm_config_cache:-$REAL_HOME/.npm}"
export PATH="$CARGO_HOME/bin:$PATH"

# Linux resolves config/data dirs from XDG_* before HOME.
export XDG_CONFIG_HOME="$DEV_HOME/.config"
export XDG_DATA_HOME="$DEV_HOME/.local/share"
export XDG_CACHE_HOME="$DEV_HOME/.cache"
export XDG_STATE_HOME="$DEV_HOME/.local/state"

mkdir -p "$DEV_HOME"
export HOME="$DEV_HOME"

cd "$(dirname "$0")/.."

cmd="${1:-app}"
[ $# -gt 0 ] && shift

case "$cmd" in
  app)
    if pgrep -x skills-manager >/dev/null 2>&1; then
      echo "dev-isolated: another skills-manager is running; quit it first (single instance)" >&2
      exit 1
    fi
    echo "dev-isolated: HOME=$HOME"
    exec npm run tauri:dev
    ;;
  test)
    cd src-tauri
    exec cargo test "$@"
    ;;
  cli)
    exec node scripts/run-rust-cli.mjs cli "$@"
    ;;
  path)
    echo "$DEV_HOME"
    ;;
  *)
    echo "usage: $0 {app|test|cli|path} [args...]" >&2
    exit 2
    ;;
esac
