# Testing

Run everything: `cargo test --workspace` (or `scripts/check.sh`).

## Automated tests (all passing on Linux at the time of writing: 79 tests, 0 failures)

| Level | Where | What is checked |
|---|---|---|
| Unit | `core` | config defaults/overrides/validation, digest ignores timestamps, task-id rules, protocol round-trip, unknown requests rejected |
| Unit | `storage` | schema creation + migration idempotence, single local device, de-duplicated upserts, online→offline→reconnect state machine, trust persistence, atomic registry replace (add/change/delete), cascade delete, metrics prune, sync-state keeps last success on error, history constraints, search (host/location/status, filters, AND terms, wildcard escaping) |
| Unit | `security` | sign/verify, tamper detection, id spoofing, stale timestamp, nonce replay + expiry, key file stable and 0600 |
| Unit | `transport` | framing, oversize refusal, authenticated ping, identity pinning, garbage/replay/tampered requests get no answer, refused connection |
| Unit | `task_executor` | allow-list, flag injection, project must be registered, required files, config override of built-ins, no shell interpretation of metacharacters, exit codes + stderr, timeout kill, output cap, missing program |
| Unit | `registry` | Git branch/remote/worktree/detached HEAD, depth + ignore rules, file metadata limits, Docker JSON parsing, port probe running→stopped |
| Unit | `sync` | snapshot apply/reconcile, wrong identity rejected with nothing written, remote data cannot touch local rows, unchanged digest omits registry |
| UI | `dashboard` | every screen renders (empty and populated) via Ratatui `TestBackend`; loading, offline and daemon-stopped states |
| Integration | `crates/daemon/tests/two_daemons.rs` | two real daemons over TCP — see mapping below |

## Specification scenarios → where verified

| # | Scenario | Verified by |
|---|---|---|
| 1 | A discovers B | integration test registers B by address (mDNS path: unit-tested pieces + manual, see below); duplicates not created |
| 2 | Both register local metadata | integration test + demo script |
| 3 | A finds B's project | integration test, `demo-two-instances.sh` step 3 |
| 4 | A shows B's CPU/RAM/disk | integration test (metrics synced), demo step 4 |
| 5–6 | B unavailable → offline, last-known data shown | integration test (waits for `offline`, search still returns data flagged offline), demo |
| 7 | B reconnects, metadata updated | integration test (new project created while B is down appears after restart), demo |
| 8 | approved task on B | integration test + demo (`echo`-based test task) |
| 9 | unauthorised request rejected | integration test: untrusted identity gets `unauthorized` for task + snapshot, rejection recorded; trusted caller refused for non-allow-listed task and for flag injection |
| 10 | works without internet | all of the above run on loopback with no external network; CLI reads local SQLite |

## Not verified automatically
* **mDNS between two physical machines.** The mDNS wrapper is only unit-tested (id/hostname handling);
  real multicast needs a LAN. To test: start two daemons on two devices with `enable_mdns = true`, run
  `daemonone devices` on each within ~10 s. If nothing appears, check firewall (UDP 5353) / Wi-Fi client isolation.
* **Docker integration** beyond parsing sample `docker ps` output (the sandbox had no running Docker daemon).
* **macOS / Windows.**
* **The interactive dashboard with a real keyboard** (rendering is tested; key handling is exercised manually only).

## Performance / overhead
`scripts/measure-overhead.sh` samples a running daemon. Measured once (idle, release build, Linux VM, no scan roots):
RSS ≈ 9 MB, 7 threads, ≈1 CPU tick (0.01 s) per 30 s. A large `scan.roots` raises scan cost every
`registry_scan_interval_secs`; tune `max_depth`, `max_entries`, the interval.

## Manual two-machine checklist
1. `daemonone start -b` on both; `daemonone devices` shows the other within ~10 s.
2. `trust add` on both; `daemonone sync`; `daemonone search <something on the other machine>`.
3. `daemonone tasks run <other> cargo-test --project <name>`.
4. Disconnect the other machine; after ~30 s it is `OFFLINE` but searches still return its items.
5. Reconnect; `daemonone devices` shows online again and `daemonone sync` reports up to date.
6. From a third machine that is **not** trusted, `tasks run` must be refused (`unauthorized`).
