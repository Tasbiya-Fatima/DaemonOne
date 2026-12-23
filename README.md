# DaemonOne
Local-first peer-to-peer coordination for your own devices: discover machines, search projects and services, monitor resources and run approved tasks. Built with Rust, Tokio and SQLite.

# DaemonONE

**A local-first, peer-to-peer coordination tool for developers who own more than one machine.**

Each device runs a small Rust daemon that discovers the others on your LAN, keeps a local SQLite registry of what lives where, and runs a limited set of approved tasks on trusted peers. There is no cloud server.

## Features

- **Device discovery** with mDNS, or manual peer addresses when multicast is blocked
- **Cross-device search** for projects, services, files, devices and tasks
- **Resource view** of CPU, RAM and disk for every device
- **Offline awareness**: last-known data stays available when a device disconnects
- **Approved tasks only**: a fixed allow-list, no remote shell
- **Signed messages** using Ed25519, with replay protection
- **Terminal dashboard** built with Ratatui

Only metadata is exchanged. File contents are never copied, and CPU, RAM and storage are not pooled.

## Tech Stack

Rust, Tokio, SQLite (bundled), mdns-sd, sysinfo, clap, Ratatui

## Getting Started

### Prerequisites

- Rust 1.75 or newer
- A C compiler (SQLite is built from source)
- Docker (optional, for container discovery and Compose tasks)

### Build and test

```bash
git clone https://github.com/<your-username>/daemonone.git
cd daemonone
cargo build --release
cargo test --workspace
```

### Demo on one machine

```bash
scripts/demo-two-instances.sh
```

This starts two daemons (a "laptop" and a "desktop") and walks through search, resource view, task execution, rejection, offline detection and reconnection.

### Run on real devices

Install the binary on each device:

```bash
cargo install --path crates/cli
daemonone init
```

Set `scan.roots` in `~/.daemonone/config.toml` to your project folders, then:

```bash
daemonone start --background
daemonone identity             # shows this device's ID
daemonone trust add <peer-id>  # run on BOTH machines
daemonone sync
daemonone dashboard
```

Allow TCP 7878 and UDP 5353 (mDNS) through the firewall. If discovery fails, use `daemonone peers add <ip>:7878`.

## Commands

| Command | Purpose |
|---|---|
| `init`, `identity` | Create config and device key, show device ID |
| `start`, `stop`, `status` | Manage the daemon |
| `devices`, `resources`, `projects`, `services` | View the registry |
| `search <words>` | Search across devices |
| `sync` | Pull metadata from trusted peers |
| `tasks list`, `tasks run`, `tasks history` | Work with approved tasks |
| `trust`, `peers` | Manage trusted devices and peers |
| `dashboard` | Open the terminal UI |

Example:

```bash
daemonone search postgres
daemonone tasks run desktop cargo-test --project billing-api
```

## Project Structure

```
crates/
  core/           shared types, config, protocol
  storage/        SQLite schema, repositories, search
  security/       keys, signed envelopes, replay guard
  transport/      framed TCP server and client
  discovery/      mDNS advertise and browse
  monitoring/     CPU, RAM, disk and network sampling
  registry/       Git, file, service and Docker collectors
  sync/           peer manager, offline detection, sync
  task_executor/  allow-list validation and execution
  daemon/         background service and control channel
  cli/            daemonone binary
  dashboard/      terminal UI
config/  docs/  scripts/
```

See [Architecture](docs/ARCHITECTURE.md) and [Testing](docs/TESTING.md) for details.

## Security Notes

- Traffic is **signed but not encrypted**. Use it on a trusted LAN or through a VPN such as WireGuard or Tailscale.
- A trusted peer can build and test your registered projects, which runs their build scripts. Trust only devices you control.

## Limitations

- Tested on Linux. macOS and Windows are untested.
- mDNS discovery between two physical machines and Docker integration still need real-world testing.
- Any registry change re-sends that device's full registry.
