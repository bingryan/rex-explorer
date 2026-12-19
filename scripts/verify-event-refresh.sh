#!/bin/sh
# Live verification of the right-sidebar panel's event-driven refresh path.
#
# Starts a throwaway Rex session with two panels (leader + follower), adds a
# probe window, and asserts both panels show the probe row in SPACES within
# two seconds while the panel refresh interval is five seconds. A timed tick
# therefore cannot explain the update.
#
# Usage: scripts/verify-event-refresh.sh
# Requires: rex on PATH, a running Rex server, perl, and a release build at
# target/release/rex-explorer (override with REX_EXPLORER_BIN).
set -eu

BIN="${REX_EXPLORER_BIN:-target/release/rex-explorer}"
REFRESH="${REFRESH:-5}"
DEADLINE="${EVENT_DEADLINE:-2}"
LABEL="rex-explorer panel"

[ -x "$BIN" ] || { echo "error: $BIN not built (cargo build --release)" >&2; exit 1; }
command -v rex >/dev/null || { echo "error: rex CLI not on PATH" >&2; exit 1; }
command -v perl >/dev/null || { echo "error: perl is required for timing" >&2; exit 1; }

case "$BIN" in
  /*) ;;
  *) BIN="$(pwd)/$BIN" ;;
esac

SESSION=""
cleanup() {
  if [ -n "$SESSION" ]; then
    rex session kill "$SESSION" >/dev/null 2>&1 || true
  fi
}
trap cleanup 0 1 2 15

now() {
  perl -MTime::HiRes=time -e 'printf "%.3f", time'
}

capture() {
  rex block capture -s "$SESSION" -b "$1" 2>/dev/null || true
}

panel_blocks() {
  rex api call session.list_blocks -s "$SESSION" \
    | sed 's/{"block_id"/\n{"block_id"/g' \
    | grep "\"label\":\"$LABEL\"" \
    | sed -n 's/.*"block_id":"\([^"]*\)".*/\1/p'
}

wait_ready() {
  block=$1
  i=0
  while [ "$i" -lt 50 ]; do
    if capture "$block" | grep -q 'SPACES'; then
      return 0
    fi
    sleep 0.1
    i=$((i + 1))
  done
  return 1
}

SESSION=$(rex session new "event-refresh-$$" --json \
  | sed -n 's/.*"session_id": *"\([^"]*\)".*/\1/p' | head -1)
[ -n "$SESSION" ] || { echo "error: could not create a test session" >&2; exit 1; }

ANCHOR=$(rex window ls --json -s "$SESSION" \
  | sed -n 's/.*"block_id": *"\([^"]*\)".*/\1/p' | head -1)
[ -n "$ANCHOR" ] || { echo "error: could not find the test session's first block" >&2; exit 1; }

rex split -b "$ANCHOR" -s "$SESSION" --split=right --ratio=28 \
  --label "$LABEL" --keep-open -- \
  "$BIN" panel --refresh "$REFRESH" --session "$SESSION" >/dev/null
SECOND_JSON=$(rex window new -s "$SESSION" "sidebar-2" --json -- sleep 300)
SECOND=$(printf '%s\n' "$SECOND_JSON" \
  | sed -n 's/.*"\(block:[^"]*\)".*/\1/p' | head -1)
[ -n "$SECOND" ] || { echo "error: could not create the second sidebar window" >&2; exit 1; }
rex split -b "$SECOND" -s "$SESSION" --split=right --ratio=50 \
  --label "$LABEL" --keep-open -- \
  "$BIN" panel --refresh "$REFRESH" --session "$SESSION" >/dev/null

PANELS=""
i=0
while [ "$i" -lt 50 ]; do
  PANELS=$(panel_blocks || true)
  count=$(printf '%s\n' "$PANELS" | grep -c . || true)
  [ "$count" -ge 2 ] && break
  sleep 0.1
  i=$((i + 1))
done
P1=$(printf '%s\n' "$PANELS" | sed -n '1p')
P2=$(printf '%s\n' "$PANELS" | sed -n '2p')
[ -n "$P1" ] && [ -n "$P2" ] || {
  echo "error: expected two '$LABEL' blocks, got: $PANELS" >&2
  exit 1
}

wait_ready "$P1" || { echo "error: panel $P1 never rendered SPACES" >&2; exit 1; }
wait_ready "$P2" || { echo "error: panel $P2 never rendered SPACES" >&2; exit 1; }

PROBE="probe-$$"
BEFORE1=$(capture "$P1")
BEFORE2=$(capture "$P2")
case "$BEFORE1$BEFORE2" in
  *"$PROBE"*) echo "error: probe label already present before creating the window" >&2; exit 1 ;;
esac

START=$(now)
rex window new -s "$SESSION" "$PROBE" --focus=false -- sleep 300 >/dev/null
seen1=0
seen2=0
i=0
while [ "$i" -lt 20 ]; do
  C1=$(capture "$P1")
  C2=$(capture "$P2")
  case "$C1" in *"$PROBE"*) seen1=1 ;; esac
  case "$C2" in *"$PROBE"*) seen2=1 ;; esac
  [ "$seen1" -eq 1 ] && [ "$seen2" -eq 1 ] && break
  sleep 0.1
  i=$((i + 1))
done
END=$(now)
ELAPSED=$(perl -e 'printf "%.3f", $ARGV[1] - $ARGV[0]' "$START" "$END")

echo "panels=$P1,$P2 probe=$PROBE elapsed=${ELAPSED}s"
if [ "$seen1" -ne 1 ] || [ "$seen2" -ne 1 ]; then
  echo "FAIL both panels did not show the probe row within ${DEADLINE}s (leader=$seen1 follower=$seen2)"
  exit 1
fi
if perl -e 'exit($ARGV[0] < $ARGV[1] ? 0 : 1)' "$ELAPSED" "$DEADLINE"; then
  echo "PASS both panels showed the probe row in ${ELAPSED}s (refresh ${REFRESH}s)"
else
  echo "FAIL probe row appeared after ${ELAPSED}s, deadline ${DEADLINE}s"
  exit 1
fi
