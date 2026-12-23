#!/usr/bin/env bash
# Run two DaemonONE daemons on ONE machine (different data dirs and ports) and
# walk through the main scenarios. Requires a built binary:
#   cargo build --release
# Usage: scripts/demo-two-instances.sh
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${DAEMONONE_BIN:-$ROOT/target/release/daemonone}"
[ -x "$BIN" ] || { echo "Build first: cargo build --release"; exit 1; }

DEMO="$(mktemp -d)"
A="$DEMO/a"; B="$DEMO/b"
mkdir -p "$A" "$B" "$DEMO/a-projects/daemonone-dev/.git" "$DEMO/b-projects/billing-api/.git"
echo 'ref: refs/heads/main' > "$DEMO/a-projects/daemonone-dev/.git/HEAD"
echo 'ref: refs/heads/develop' > "$DEMO/b-projects/billing-api/.git/HEAD"
printf '[package]\nname="billing-api"\nversion="0.1.0"\n' > "$DEMO/b-projects/billing-api/Cargo.toml"

cat > "$A/config.toml" <<EOF
device_name = "laptop"
data_dir = "$A"
listen_addr = "127.0.0.1"
listen_port = 7881
control_port = 7891
enable_mdns = false
heartbeat_interval_secs = 2
sync_interval_secs = 5
peer_failure_threshold = 2
[scan]
roots = ["$DEMO/a-projects"]
enable_docker = false
EOF
cat > "$B/config.toml" <<EOF
device_name = "desktop"
data_dir = "$B"
listen_addr = "127.0.0.1"
listen_port = 7882
control_port = 7892
enable_mdns = false
heartbeat_interval_secs = 2
sync_interval_secs = 5
peer_failure_threshold = 2
[scan]
roots = ["$DEMO/b-projects"]
enable_docker = false
[[tasks]]
id = "hello"
description = "prints a greeting (demo task)"
program = "echo"
args = ["hello from desktop"]
EOF

da() { "$BIN" --config "$A/config.toml" "$@"; }
db() { "$BIN" --config "$B/config.toml" "$@"; }
cleanup() { da stop >/dev/null 2>&1 || true; db stop >/dev/null 2>&1 || true; echo "demo data: $DEMO"; }
trap cleanup EXIT

step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }

step "Start both daemons"
da start --background
db start --background
sleep 2

step "1. Laptop registers desktop (static peer; use mDNS on a real LAN)"
da peers add 127.0.0.1:7882
A_ID="$(da identity 2>/dev/null)"
B_ID="$(db identity 2>/dev/null)"

step "Mutual trust (what you would do on each machine)"
da trust add "$B_ID"
db trust add "$A_ID"
sleep 1
da sync

step "3. Search for a project hosted on the desktop"
da search billing

step "4. Desktop CPU / RAM / disk as seen from the laptop"
da resources

step "8. Approved task on the desktop"
da tasks run desktop hello

step "9. Unauthorised / non-allow-listed request is rejected"
da tasks run desktop rm-rf || true

step "5/6. Desktop goes away -> marked OFFLINE, last-known data kept"
db stop
sleep 7
da devices
da search billing

step "7. Desktop returns -> metadata reconciled"
mkdir -p "$DEMO/b-projects/analytics/.git"; echo 'ref: refs/heads/main' > "$DEMO/b-projects/analytics/.git/HEAD"
db start --background
sleep 12
da devices
da search analytics
