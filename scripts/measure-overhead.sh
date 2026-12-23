#!/usr/bin/env bash
# Measure the resident memory and CPU time of a running daemon (Linux/macOS).
# Usage: scripts/measure-overhead.sh [seconds]   (default 30)
set -euo pipefail
SECS="${1:-30}"
PID="$(pgrep -nx daemonone || true)"
[ -n "$PID" ] || { echo "no running 'daemonone' process; start one with 'daemonone start --background'"; exit 1; }
echo "pid $PID, sampling for ${SECS}s"
START_CPU="$(ps -o cputime= -p "$PID" | tr -d ' ')"
sleep "$SECS"
echo "RSS (KiB): $(ps -o rss= -p "$PID" | tr -d ' ')"
echo "CPU time at start: $START_CPU   now: $(ps -o cputime= -p "$PID" | tr -d ' ')"
echo "DB size: $(du -h "${DAEMONONE_HOME:-$HOME/.daemonone}/daemonone.db" 2>/dev/null | cut -f1)"
