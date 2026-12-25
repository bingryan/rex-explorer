#!/bin/sh
# One-line uninstaller for rex-explorer, the counterpart of install.sh.
#
# When the rex-explorer CLI is still reachable it does everything:
# `rex-explorer uninstall` strips the Lua adapter block it added to Rex's
# init.lua (backed up first), removes the ~/.local/bin symlinks and the
# version directories install.sh unpacked, and leaves app data alone.
# This script is only the fallback for a CLI that is already gone.
#
# App data is NOT touched: database.sqlite and plugin manifests live in
# the platform application-data directory (~/Library/Application Support/
# rex-explorer on macOS, ~/.local/share/rex-explorer on Linux — the same
# directory the installer uses on Linux, so only version directories are
# removed, never the whole directory). Delete it yourself for a full purge.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/bingryan/rex-explorer/main/scripts/uninstall.sh | sh
#
# Override the locations with REX_EXPLORER_BIN_DIR and
# REX_EXPLORER_DATA_DIR (same defaults as install.sh).
set -eu

BIN_DIR="${REX_EXPLORER_BIN_DIR:-$HOME/.local/bin}"
DATA_DIR="${REX_EXPLORER_DATA_DIR:-$HOME/.local/share/rex-explorer}"

log() { printf 'uninstall.sh: %s\n' "$*" >&2; }

# Preferred path: the CLI owns the whole uninstall, including the
# init.lua adapter block.
if command -v rex-explorer >/dev/null 2>&1; then
  exec rex-explorer uninstall
fi

log "rex-explorer is not on PATH; falling back to manual removal"
log "(the init.lua adapter block cannot be stripped without the CLI; remove it by hand — it is fenced with the marker comment)"

# 1. Remove the symlinks install.sh created.
for binary in rex-explorer rex-explorer-plugin-example rex-explorer-plugin-git rex-explorer-plugin-github rex-explorer-plugin-tasks; do
  rm -f "$BIN_DIR/$binary"
done
log "removed symlinks from $BIN_DIR"

# 2. Remove the version directories install.sh unpacked. Never the whole
#    DATA_DIR: on Linux the app keeps its database in the same directory.
removed=0
for dir in "$DATA_DIR"/v[0-9]*; do
  [ -d "$dir" ] || continue
  rm -rf "$dir"
  removed=$((removed + 1))
done
if [ "$removed" -gt 0 ]; then
  log "removed $removed version director(y|ies) under $DATA_DIR"
else
  log "no version directories under $DATA_DIR"
fi
rmdir "$DATA_DIR" 2>/dev/null || true

log "done"
log "left in place: app data (database.sqlite, plugin manifests) under the platform application-data directory"
