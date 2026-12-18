#!/bin/sh
# Live verification of the right-sidebar panel's "Select Project" path.
#
# The final step — clicking a row in Rex's picker — cannot be scripted: the
# picker is drawn by the Rex app and answered by a person. Everything on
# either side of that click is checkable, and this script does it:
#
#   1. the action is registered in the palette (the click would land here);
#   2. (CHECK_PICKER=1) the action run the way the palette runs it reaches
#      the picker instead of failing early — it really opens a modal in the
#      app, which you must dismiss by hand afterwards;
#   3. the selection the picker would store retargets a LIVE panel with no
#      restart (the write the action does, driven directly through the CLI);
#   4. clearing the selection falls back to the recency default;
#   5. no selection file is left behind.
#
# Usage: scripts/verify-panel-select.sh PROJECT_A PROJECT_B
#   PROJECT_A: the default (most recently opened) project, shown before.
#   PROJECT_B: a different project to switch to.
#   CHECK_PICKER=1 also runs step 2.
# Requires: a running Rex server, a live panel block in the current session,
# and the release CLI built (cargo build --release).
set -eu

BIN="${REX_EXPLORER_BIN:-target/release/rex-explorer}"
LABEL="rex-explorer panel"
REFRESH_WAIT="${REFRESH_WAIT:-7}"

[ -x "$BIN" ] || { echo "error: $BIN not built (cargo build --release)" >&2; exit 1; }
command -v rex >/dev/null || { echo "error: rex CLI not on PATH" >&2; exit 1; }

SESSION=$(rex api call session.view -s "${REX_BLOCK:?REX_BLOCK is not set}" \
  | sed -n 's/.*"session_id":"\([^"]*\)".*/\1/p')
[ -n "$SESSION" ] || { echo "error: can't read the session id" >&2; exit 1; }

BLOCK=$(rex api call session.list_blocks -s "$SESSION" \
  | sed 's/{"block_id"/\n{"block_id"/g' \
  | grep "\"label\":\"$LABEL\"" \
  | sed -n 's/.*"block_id":"\([^"]*\)".*/\1/p')
[ -n "$BLOCK" ] || { echo "error: no live '$LABEL' block in $SESSION" >&2; exit 1; }

# The selected project's header line: `name · ~/path`. The PROJECTS block
# above it repeats `·` on repository rows, so match the header's own shape.
selected() {
  rex block capture -b "$BLOCK" 2>/dev/null \
    | grep -m1 '· ~/' \
    | sed 's/ *$//; s/ ·.*//'
}

fail=0
check() {
  if [ "$2" = "$3" ]; then
    printf 'ok   %s (%s)\n' "$1" "$3"
  else
    printf 'FAIL %s: expected %s, got %s\n' "$1" "$3" "$2"
    fail=1
  fi
}

echo "panel=$BLOCK session=$SESSION"

# 1. The action is in the palette.
if rex actions --json | grep -q '"explorer_panel_select"'; then
  echo "ok   explorer_panel_select is registered"
else
  echo "FAIL explorer_panel_select is not registered"
  fail=1
fi

# 2. (opt-in) The action, run the way the palette runs it, reaches the
#    picker.
#
#    client.action with origin=palette performs the action in the Rex app's
#    own client context -- the same path a palette click takes -- so this is
#    as close to the click as a script gets. It is OPT-IN because it has a
#    side effect: the app really shows the picker, the CLI's timeout does not
#    close it, and the modal stays open until a person dismisses it. While it
#    is open, further client.action calls come back empty. That is Rex's
#    behaviour, not the panel's, but it makes this step unsuitable by default.
#
#    Run it with CHECK_PICKER=1 and dismiss the picker in the app after.
if [ "${CHECK_PICKER:-0}" = "1" ]; then
  control=$(rex api call client.action -s "$SESSION" \
    "{\"action\":\"explorer_refresh\",\"session_id\":\"$SESSION\",\"origin\":\"palette\"}" \
    --timeout 8s 2>&1 || true)
  case "$control" in
    *'"ok":true'*) echo "ok   a picker-free action returns through client.action" ;;
    *) echo "FAIL the control action did not return: $control"; fail=1 ;;
  esac
  sleep 1
  out=$(rex api call client.action -s "$SESSION" \
    "{\"action\":\"explorer_panel_select\",\"session_id\":\"$SESSION\",\"origin\":\"palette\"}" \
    --timeout 8s 2>&1 || true)
  case "$out" in
    *"timed out"*|*"deadline exceeded"*)
      echo "ok   the palette path reaches the picker (dismiss it in the app now)" ;;
    *) echo "FAIL the palette path did not reach the picker: $out"; fail=1 ;;
  esac
else
  echo "skip the palette-click check (set CHECK_PICKER=1 to run it)"
fi

# 3. The write the picker performs retargets a live panel, no restart.
if ! "$BIN" panel --select "$2" --session "$SESSION" >/dev/null 2>&1; then
  echo "FAIL $BIN refused to select $2"
  exit 1
fi
sleep "$REFRESH_WAIT"
check "selecting $2 retargets the live panel" "$(selected)" "$2"

# 4. Clearing falls back to the recency default ($1).
"$BIN" panel --select "" --session "$SESSION" >/dev/null
sleep "$REFRESH_WAIT"
check "clearing falls back to $1" "$(selected)" "$1"

# 5. Nothing is left behind.
if ls "$HOME/Library/Application Support/rex-explorer/" 2>/dev/null | grep -q '^panel-selection'; then
  echo "FAIL a selection file was left behind"
  fail=1
else
  echo "ok   no selection file left behind"
fi

[ "$fail" -eq 0 ] && echo "PASS" || { echo "FAILED"; exit 1; }
