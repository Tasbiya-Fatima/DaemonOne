# DaemonONE

A local-first, peer-to-peer coordination environment for developers who own several
machines (laptop, desktop, home server). Each machine runs a small Rust daemon that
discovers the others on the LAN, keeps a **local SQLite registry** of what lives where,
and can run a short **allow-list of approved tasks** on trusted peers.

What it is **not**: it does not pool CPU/RAM/storage, it is not a distributed
filesystem (only *metadata* is exchanged, never file contents), it has no cloud
server, and it offers **no remote shell** — only pre-defined tasks.

Stack: **Rust** + **Tokio** + **SQLite** (bundled), plus mDNS-SD for discovery,
`sysinfo` for metrics, and Ratatui for the dashboard.

## Run it locally (step by step)

### 1. Prerequisites
* Rust 1.75+ (`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`, then restart the shell)
* A C compiler (SQLite is compiled from source): `build-essential` on Debian/Ubuntu,
  Xcode command line tools on macOS, MSVC build tools on Windows
* Optional: `docker` (container discovery and Compose tasks)

### 2. Build and test
```bash
cd daemonone
cargo build --release          # binary: target/release/daemonone
cargo test --workspace         # unit + two-daemon integration test
```
Optional install: `cargo install --path crates/cli` (puts `daemonone` on your PATH).
Below, `daemonone` means `target/release/daemonone` or the installed binary.

### 3. Quick demo on ONE machine (two daemons)
```bash
scripts/demo-two-instances.sh
```
It starts two daemons with separate data dirs, registers them as peers, trusts each
other, and walks through search, resource view, approved task, rejection, offline
detection with last-known data, and reconnection.

### 4. Run it for real
```bash
daemonone init                     # writes ~/.daemonone/config.toml and creates the device key
$EDITOR ~/.daemonone/config.toml   # set scan.roots = ["/home/you/projects"]
daemonone start --background       # or `daemonone start` for foreground logs
daemonone status
daemonone dashboard                # terminal UI (alias: tui)
daemonone stop
```

### 5. Two or more real devices
1. Install and `daemonone start --background` on each device (same LAN; allow
   **TCP 7878** and **UDP 5353/mDNS** in the firewall).
2. Within ~10 s `daemonone devices` on each machine lists the others (discovered via mDNS).
   If mDNS is blocked (VPN, different subnet, some Wi-Fi), add the peer by address:
   `daemonone peers add 192.168.1.50:7878` (or `static_peers` in config.toml).
3. **Trust each other — on both machines.** Trust is checked by the machine that *serves* data:
   ```bash
   # on A:  daemonone trust add <B id>     (daemonone devices shows a 12-char prefix)
   # on B:  daemonone trust add <A id>     (get it with `daemonone identity` on A)
   ```
   Without mutual trust a peer is only visible (name/OS/availability): no metadata, no tasks.
4. `daemonone sync` (also runs automatically), then:
   ```bash
   daemonone search postgres          # which device hosts it, where, online/offline, last updated
   daemonone resources                # CPU / RAM / disk per device (last reported)
   daemonone projects ; daemonone services
   daemonone tasks                    # approved tasks per device
   daemonone tasks run desktop cargo-test --project billing-api
   daemonone tasks run desktop cargo-build --project billing-api --flag=--release
   daemonone tasks history
   ```
5. Unplug B: after ~30 s (3 missed heartbeats) A marks it **OFFLINE** and keeps showing its
   last-known data. When B returns, A detects it and re-synchronises automatically.

## Commands

| Command | Purpose |
|---|---|
| `init` / `identity` | create config + device key / print this device's id |
| `start [-b]` / `stop` / `status` | daemon lifecycle |
| `devices` / `resources` / `projects` / `services` | registry views (work offline, read SQLite directly) |
| `search <words> [-k kind] [-d device]` | cross-device search |
| `sync [-d device]` | pull metadata from trusted peers now |
| `tasks [list|run|history]` | approved tasks |
| `trust list|add|remove`, `peers add|list` | trusted-device list, peers without mDNS |
| `dashboard` | Ratatui UI: Overview, Devices, Resources, Projects, Services, Search, Tasks, Sync |

Dashboard keys: `Tab`/`1-8` switch screen, `↑↓` move, `r` refresh, `q` quit; Search: `/` edit,
`k` type filter, `d` device filter; Tasks: `←→` column, `Enter` run, `y` confirm.

## Configuration
See [`config/daemonone.example.toml`](config/daemonone.example.toml) (every key documented).
Data lives in `~/.daemonone` (override with `DAEMONONE_HOME` or `data_dir`):
`daemonone.db` (SQLite), `identity.key` (private key, mode 0600), `daemonone.log`.
Multiple instances on one machine need different `data_dir`, `listen_port`, `control_port`.

## Layout
```
crates/core          shared types, config, wire messages        crates/security   keys, signed envelopes, replay guard
crates/storage       SQLite schema + repositories + search      crates/transport  framed TCP protocol, server + client
crates/monitoring    CPU/RAM/disk/net sampling                  crates/discovery  mDNS advertise/browse
crates/registry      Git/file/service/Docker collectors         crates/sync       peer manager, offline detection, sync
crates/task_executor allow-list validation + safe execution     crates/daemon     wires everything, control channel
crates/cli           `daemonone` binary                         crates/dashboard  Ratatui UI
config/ docs/ scripts/
```
Details: [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md), [`docs/TESTING.md`](docs/TESTING.md).

## Security model in one paragraph
Device id = Ed25519 public key. Every request/response is signed; stale and replayed messages are
rejected; a reply must be signed by the id you expected. Sending metadata or running tasks requires the
caller to be in the receiver's trusted list. Tasks come from a fixed allow-list (program + args fixed;
callers choose only the task id, a project registered *on the target*, and pre-approved flags), run
without a shell, with timeout and output cap, and every attempt is logged.
**Limits:** traffic is signed but **not encrypted** (use it on a trusted LAN or inside a VPN such as
WireGuard/Tailscale); a trusted peer can run builds/tests of your registered projects, which executes
those projects' own build scripts — only trust devices you control.

## Known limitations
* mDNS needs multicast; some networks block it (use `peers add` / `static_peers`).
* Search/registry data of other devices is last-known and refreshed every ~30 s while they are online.
* Files: metadata only, capped by `scan.max_entries`; any change re-sends that device's registry (no deltas).
* Tested on Linux. macOS/Windows should build but are untested; Windows has no key-file permission hardening.
