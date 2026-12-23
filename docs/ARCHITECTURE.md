# DaemonONE architecture

## 1. Big picture

```
                 ┌──────────── device A ────────────┐        ┌──────────── device B ────────────┐
 daemonone CLI ─▶│ SQLite (WAL)  ◀── daemon ──▶ TCP │◀──────▶│ TCP ◀── daemon ──▶ SQLite (WAL) │◀─ CLI / dashboard
 dashboard ─────▶│  devices peers projects services │ signed │                                  │
                 │  files metrics tasks sync history│ JSON   │                                  │
                 └──────────▲───────────────────────┘        └──────────────────────────────────┘
                            └── mDNS (_daemonone._tcp.local.) on the LAN ──┘
```
Everything a UI shows is read from the **local** database. Remote devices only ever reach it through
the sync path, which is why last-known data survives disconnection.

## 2. Modules (crates) and their purpose

| Crate | Purpose |
|---|---|
| `core` | `Config`, `Error`, data model (`DeviceRow`, `ProjectMeta`, `TaskDef`, …), peer protocol messages, formatting helpers. No I/O except config reading. |
| `storage` | Schema v1 (9 tables, FKs, CHECKs, indexes, `PRAGMA user_version` migration), `Db` handle, transactional repositories, SQL search. |
| `security` | `Identity` (Ed25519, key file 0600), signed `Envelope`, freshness check, `NonceCache`. |
| `transport` | Length-prefixed JSON frames; `Server` (authenticates, then calls a `RequestHandler`) and `Client` (verifies the replier's identity). |
| `discovery` | mDNS-SD advertise + browse, emits `DiscoveryEvent`. |
| `monitoring` | `sysinfo` sampler + Tokio loop writing `resource_metrics`. |
| `registry` | Collectors: Git repos (reads `.git/HEAD` and `config` directly), file metadata, TCP port probes, `docker ps -a`; `refresh_local`. |
| `task_executor` | Allow-list, validation, shell-free execution with timeout/output cap. |
| `sync` | Snapshot build/apply, `sync_with_peer`, `run_remote_task`, peer manager (heartbeats, offline/reconnect, auto-sync). |
| `daemon` | `start()` wires all tasks; request handler (**authorization lives here**); localhost control channel. |
| `cli`, `dashboard` | User interfaces. |

## 3. The five registry layers

| Layer | Source | Tables |
|---|---|---|
| Data | bounded directory walk (name, path, size, mtime) | `files_metadata` |
| Project | Git repos under `scan.roots`: branch, remote, workspace kind, build targets | `projects` |
| Service | port probes (PostgreSQL, MySQL, Redis, MongoDB, API ports) + Docker containers | `services` |
| Resource | CPU %, RAM, disk total/free, network byte counters, availability | `resource_metrics`, `devices.status` |
| Execution | the device's task allow-list | `approved_tasks`, `task_execution_history` |

A port service is only created once seen running; afterwards it turns `stopped` if the port closes,
so a machine never claims to host something it never ran.

## 4. Workflow

1. `daemonone start` → open DB, load/create key, register local device, publish allow-list, bind listener,
   spawn: peer server, monitor loop, registry loop, peer manager, mDNS, control channel.
2. mDNS announces `id`, `name`, `os`. A *Found* event inserts a placeholder device (de-duplicated by id)
   and a peer row, then the manager **pings the announced address**. Only a reply signed by that id
   marks the peer online — mDNS claims alone are never believed.
3. Heartbeat every `heartbeat_interval_secs`. Success resets the failure counter; `peer_failure_threshold`
   consecutive failures flip the peer to `disconnected` and the device to `offline`
   (`peers.last_disconnected_at` set). Rows are never deleted.
4. When a peer becomes reachable (first contact **or reconnection**) and is trusted, the manager runs
   `sync_with_peer`; it also re-syncs every `sync_interval_secs` and after a failed sync.
5. Sync = `GetSnapshot{known_digest}`. The server answers with device info, latest metrics and, if the
   registry digest changed, the whole registry. The client stores it under the **signer's** id in
   **one SQLite transaction** (replace = additions, changes and deletions reconciled atomically),
   then records `sync_state` (attempt/success time, digest, error).
6. Search is SQL over the local tables, so offline devices' items appear marked `offline`.
7. `tasks run`: client signs `RunTask`; server checks authentication → trust → allow-list → parameters →
   executes → returns `TaskResult`; both sides append to `task_execution_history`.

## 5. Technology decisions

* **Peer protocol: custom signed JSON over TCP instead of gRPC.** Needs are one request/one response,
  tiny message set, identity = key pair (not CA/TLS certificates), and a small dependency surface.
  gRPC (tonic/prost + protoc) would add a code generator and a second identity system (TLS certs) without
  helping here. Cost: we maintain framing/signing ourselves and there is no encryption (see §6).
* **Pull-based sync with content digest:** simplest model that is correct after any outage, naturally
  idempotent, no tombstones needed. Cost: whole-registry transfer when anything changed.
* **One SQLite connection behind a mutex, WAL mode:** writes are short and infrequent; WAL lets CLI/dashboard
  read concurrently with the daemon. Never held across `.await`.
* **Git via direct `.git` parsing, Docker via CLI:** no `git` binary required; Docker output is stable JSON.
  (bollard/libgit2 would be heavier dependencies for the same facts.)
* **CLI reads SQLite directly:** commands work offline and with the daemon stopped.

## 6. Security

| Threat | Mitigation |
|---|---|
| Impersonating a device | id *is* the public key; signature verified on requests and replies; client pins expected id |
| Replay / stale requests | timestamp window (`max_clock_skew_secs`) + nonce cache |
| Untrusted peer reading metadata or running tasks | handler checks `peers.trusted` before `GetSnapshot`, `ListTasks`, `RunTask`; refusals are logged and recorded |
| Arbitrary command execution | no generic exec path; `task_id` must be on the local allow-list; program/args come from config; flags must exactly match `allowed_flags`; project must be registered **on the target**; no shell; stdin closed; timeout kill; 64 KiB output cap |
| Malicious peer data | snapshot stored only under the signer's id, cannot touch local rows; never used for execution (execution uses the *local* allow-list and *local* project table) |
| Oversized/garbage frames | 16 MiB cap, 10 s read timeout, 64 concurrent connections, bad envelopes dropped silently |
| Local misuse of control port | 127.0.0.1 only, random token in a 0600 file |
| Key theft | key file mode 0600 |

Not covered: **confidentiality** (envelopes are signed, not encrypted — run inside a trusted LAN/VPN, or add a
Noise/TLS layer later); a malicious *spoofed mDNS* record can only cause a peer to look offline (DoS), not
impersonate; trusted peers can trigger builds whose scripts execute project code.

## 7. Offline behaviour

* Remote rows are never removed when a peer disappears; `devices.status = offline`, `peers.state = disconnected`.
* `sync_state` keeps `last_success_at` and `last_digest` while recording the new error, so "last synced 12m ago"
  stays truthful.
* At daemon start every remote device is reset to `unknown` until verified; the CLI labels `online? (stale)` while
  the daemon is stopped. Data is described as *last-known*, never real-time.
* Nothing needs internet: discovery is link-local multicast, everything else is TCP between peers.

## 8. Resource use
Measured (release build, idle, no scan roots, 1 laptop-class VM): ~9 MB RSS, 7 threads, ≈0.01 s CPU per 30 s,
7.5 MB binary. Cost grows with scanned files (`scan.max_entries`) and the scan interval.
Re-measure with `scripts/measure-overhead.sh`.
