#!/usr/bin/env bash
# Runs a test command and, when its output stops for QUIET seconds (a hang),
# prints what every agentdove process is doing: thread stacks (macOS
# `sample`; Linux /proc wait channels) and the tails of the daemon logs.
#   tests/hang_watch.sh QUIET command…        (CI: tests/hang_watch.sh 300 tests/live.sh)
set -uo pipefail
QUIET=$1; shift
LOG=$(mktemp)
mtime() { if [ "$(uname)" = Darwin ]; then stat -f %m "$1"; else stat -c %Y "$1"; fi; }
"$@" > >(tee "$LOG") 2>&1 &
PID=$!
reported=0
while kill -0 "$PID" 2>/dev/null; do
    sleep 10
    age=$(( $(date +%s) - $(mtime "$LOG") ))
    if [ "$age" -lt "$QUIET" ]; then reported=0; continue; fi
    [ "$reported" = 1 ] && continue
    reported=1
    echo "==== hang_watch: no output for ${age}s. agentdove processes:"
    ps -axo pid,ppid,etime,command | grep "[a]gentdove"
    for p in $(pgrep -f "release/agentdove"); do
        echo "---- pid $p: $(ps -o command= -p "$p")"
        if [ "$(uname)" = Darwin ]; then
            sample "$p" 2 2>/dev/null | sed -n '/^Call graph:/,/^Total number in stack/p' | head -200
        else
            for t in /proc/"$p"/task/*; do echo "  $(cat "$t/comm") $(cat "$t/wchan" 2>/dev/null)"; done
        fi
    done
    for f in "${AGENTDOVE_TEST_DIR:-/tmp/agentdove-live}"/*/daemon.log; do
        [ -f "$f" ] && { echo "---- $f"; tail -40 "$f"; }
    done
    echo "==== hang_watch: end of report"
done
wait "$PID"
