//! Database schema (version 1). Applied once, tracked with `PRAGMA user_version`.

pub const SCHEMA_V1: &str = r#"
CREATE TABLE devices (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    hostname     TEXT NOT NULL DEFAULT '',
    os           TEXT NOT NULL DEFAULT 'unknown',
    os_version   TEXT NOT NULL DEFAULT '',
    arch         TEXT NOT NULL DEFAULT '',
    ip_address   TEXT,
    daemon_port  INTEGER CHECK (daemon_port IS NULL OR (daemon_port BETWEEN 0 AND 65535)),
    is_local     INTEGER NOT NULL DEFAULT 0 CHECK (is_local IN (0, 1)),
    status       TEXT NOT NULL DEFAULT 'unknown' CHECK (status IN ('online', 'offline', 'unknown')),
    first_seen   INTEGER NOT NULL,
    last_seen    INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
);
CREATE UNIQUE INDEX idx_devices_single_local ON devices(is_local) WHERE is_local = 1;
CREATE INDEX idx_devices_status ON devices(status);

CREATE TABLE peers (
    device_id             TEXT PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
    address               TEXT NOT NULL DEFAULT '',
    port                  INTEGER NOT NULL DEFAULT 0 CHECK (port BETWEEN 0 AND 65535),
    trusted               INTEGER NOT NULL DEFAULT 0 CHECK (trusted IN (0, 1)),
    state                 TEXT NOT NULL DEFAULT 'discovered'
                          CHECK (state IN ('discovered', 'connected', 'disconnected')),
    consecutive_failures  INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
    source                TEXT NOT NULL DEFAULT 'mdns' CHECK (source IN ('mdns', 'static')),
    last_connected_at     INTEGER,
    last_disconnected_at  INTEGER,
    created_at            INTEGER NOT NULL,
    updated_at            INTEGER NOT NULL
);
CREATE INDEX idx_peers_trusted ON peers(trusted);

CREATE TABLE files_metadata (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id   TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    path        TEXT NOT NULL,
    name        TEXT NOT NULL,
    is_dir      INTEGER NOT NULL DEFAULT 0 CHECK (is_dir IN (0, 1)),
    size_bytes  INTEGER NOT NULL DEFAULT 0 CHECK (size_bytes >= 0),
    modified_at INTEGER NOT NULL DEFAULT 0,
    updated_at  INTEGER NOT NULL,
    UNIQUE (device_id, path)
);
CREATE INDEX idx_files_name ON files_metadata(name);
CREATE INDEX idx_files_device ON files_metadata(device_id);

CREATE TABLE projects (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id     TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    name          TEXT NOT NULL,
    path          TEXT NOT NULL,
    branch        TEXT,
    remote_url    TEXT,
    workspace     TEXT,
    build_targets TEXT NOT NULL DEFAULT '[]',
    updated_at    INTEGER NOT NULL,
    UNIQUE (device_id, path)
);
CREATE INDEX idx_projects_name ON projects(name);
CREATE INDEX idx_projects_device ON projects(device_id);

CREATE TABLE services (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id   TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    kind        TEXT NOT NULL,
    source      TEXT NOT NULL CHECK (source IN ('port', 'docker')),
    port        INTEGER CHECK (port IS NULL OR (port BETWEEN 0 AND 65535)),
    status      TEXT NOT NULL CHECK (status IN ('running', 'stopped')),
    detail      TEXT NOT NULL DEFAULT '',
    updated_at  INTEGER NOT NULL,
    UNIQUE (device_id, source, name)
);
CREATE INDEX idx_services_name ON services(name);
CREATE INDEX idx_services_device ON services(device_id);

CREATE TABLE resource_metrics (
    id                    INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id             TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    cpu_percent           REAL NOT NULL CHECK (cpu_percent >= 0),
    mem_total_bytes       INTEGER NOT NULL,
    mem_used_bytes        INTEGER NOT NULL,
    disk_total_bytes      INTEGER NOT NULL,
    disk_available_bytes  INTEGER NOT NULL,
    net_rx_bytes          INTEGER NOT NULL DEFAULT 0,
    net_tx_bytes          INTEGER NOT NULL DEFAULT 0,
    sampled_at            INTEGER NOT NULL,
    UNIQUE (device_id, sampled_at)
);
CREATE INDEX idx_metrics_device_time ON resource_metrics(device_id, sampled_at DESC);

CREATE TABLE approved_tasks (
    device_id         TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    task_id           TEXT NOT NULL,
    description       TEXT NOT NULL DEFAULT '',
    command_line      TEXT NOT NULL,
    requires_project  INTEGER NOT NULL DEFAULT 0 CHECK (requires_project IN (0, 1)),
    allowed_flags     TEXT NOT NULL DEFAULT '[]',
    timeout_secs      INTEGER NOT NULL DEFAULT 600 CHECK (timeout_secs > 0),
    updated_at        INTEGER NOT NULL,
    PRIMARY KEY (device_id, task_id)
);

CREATE TABLE sync_state (
    device_id        TEXT PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
    status           TEXT NOT NULL DEFAULT 'never'
                     CHECK (status IN ('never', 'in_progress', 'ok', 'error')),
    last_attempt_at  INTEGER,
    last_success_at  INTEGER,
    last_digest      TEXT,
    last_error       TEXT,
    items_received   INTEGER NOT NULL DEFAULT 0,
    updated_at       INTEGER NOT NULL
);

CREATE TABLE task_execution_history (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id              TEXT NOT NULL,
    target_device_id     TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    requester_device_id  TEXT NOT NULL,
    direction            TEXT NOT NULL CHECK (direction IN ('incoming', 'outgoing')),
    project              TEXT,
    flags                TEXT NOT NULL DEFAULT '[]',
    status               TEXT NOT NULL
                         CHECK (status IN ('completed', 'failed', 'timeout', 'rejected', 'error')),
    exit_code            INTEGER,
    output               TEXT NOT NULL DEFAULT '',
    duration_ms          INTEGER NOT NULL DEFAULT 0,
    started_at           INTEGER NOT NULL,
    finished_at          INTEGER NOT NULL
);
CREATE INDEX idx_history_time ON task_execution_history(started_at DESC);
"#;
