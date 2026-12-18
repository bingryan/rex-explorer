#!/bin/sh
# Live verification of the plugin-action path (V3 spec §8.1: a plugin's
# action lands in Rex's command palette).
#
# The chain is four links, and three of them are scriptable:
#
#   plugin manifest declares an action id
#     → `rex-explorer plugin actions` lists it   (link 1, checked here)
#     → `setup` registers `explorer_plugin_<id>` (link 2, checked here)
#     → the palette click lands on `run`         (link 3: `rex do`, below —
#                                                 the same entry point the
#                                                 palette calls)
#     → the declaring plugin's `command.execute` (link 4, checked here)
#
# Usage: scripts/verify-plugin-actions.sh PROJECT
#   PROJECT: a registered project with a git repository, e.g. repo-a
# Requires: a running Rex server with the adapter loaded (`rex config
# reload` after install), the release CLI built, and at least one plugin
# installed that declares actions.
set -eu

BIN="${REX_EXPLORER_BIN:-target/release/rex-explorer}"
PROJECT="${1:?usage: scripts/verify-plugin-actions.sh PROJECT}"
ACTION="git.action.status"

[ -x "$BIN" ] || { echo "error: $BIN not built (cargo build --release)" >&2; exit 1; }
command -v rex >/dev/null || { echo "error: rex CLI not on PATH" >&2; exit 1; }

fail=0
check() {
  if [ "$2" = "$3" ]; then
    printf 'ok   %s\n' "$1"
  else
    printf 'FAIL %s: expected %s, got %s\n' "$1" "$3" "$2"
    fail=1
  fi
}

# 1. The CLI lists the declaration.
if "$BIN" plugin actions --format json | grep -q "\"$ACTION\""; then
  echo "ok   plugin actions lists $ACTION"
else
  echo "FAIL plugin actions does not list $ACTION (is the plugin installed with [plugin.contributions]?)"
  fail=1
fi

# 2. setup registered it as a Rex action.
NAME=$(echo "$ACTION" | tr '.-' '__' | sed 's/^/explorer_plugin_/')
if rex actions --json | grep -q "\"$NAME\""; then
  echo "ok   $NAME is registered in the palette"
else
  echo "FAIL $NAME is not registered (run \`rex config reload\`)"
  fail=1
fi

# 3+4. Running it the way the palette does reaches the declaring plugin.
out=$(rex do "$NAME" project_id="$PROJECT" 2>&1 || true)
case "$out" in
  *'"ok":true'*'"branch '*)
    echo "ok   $NAME reached the git plugin"
    ;;
  *)
    echo "FAIL $NAME did not reach the git plugin: $out"
    fail=1
    ;;
esac

# The same action without a project is refused by the plugin, not by Lua:
# the palette is global, so a project-less run must still be dispatchable.
out=$("$BIN" plugin run "$ACTION" --project no-such-project 2>&1 || true)
case "$out" in
  *'project not found'*)
    echo "ok   a typo project never reaches the plugin"
    ;;
  *)
    echo "FAIL a typo project was not refused: $out"
    fail=1
    ;;
esac

[ "$fail" -eq 0 ] && echo "PASS" || { echo "FAILED"; exit 1; }
