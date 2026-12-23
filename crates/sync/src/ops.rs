use std::time::Duration;

use daemonone_core::model::{DeviceRow, HistoryRow, PeerRow, TaskDef, TaskRequest, TaskResult};
use daemonone_core::protocol::{PeerHello, Request, Response};
use daemonone_core::time::now;
use daemonone_core::{Error, Result};
use tracing::{debug, warn};

use crate::snapshot::apply_snapshot;
use crate::SyncContext;

/// `host` + `port` -> `host:port` (IPv6 literals get brackets).
pub fn hostport(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Outcome of one synchronisation.
#[derive(Debug, Clone)]
pub struct SyncReport {
    pub device_id: String,
    /// `false` when the peer's registry digest was unchanged.
    pub changed: bool,
    pub items: usize,
}

/// Store identity facts learned from an authenticated hello.
pub(crate) fn record_hello(
    ctx: &SyncContext,
    hello: &PeerHello,
    host: &str,
    port: u16,
) -> Result<()> {
    let row = DeviceRow::from_info(&hello.device, Some(host.to_string()), Some(port), "unknown", false, now());
    ctx.db.upsert_device(&row)
}

/// Contact `addr` (`host:port`), verify who answers and register it as a
/// peer. Works without mDNS (static peers). Does *not* grant trust.
pub async fn add_static_peer(ctx: &SyncContext, addr: &str) -> Result<PeerHello> {
    let (host, port) = addr
        .rsplit_once(':')
        .and_then(|(h, p)| p.parse::<u16>().ok().map(|p| (h.trim_matches(|c| c == '[' || c == ']').to_string(), p)))
        .ok_or_else(|| Error::Config(format!("'{addr}' is not host:port")))?;

    let (resp, signer, _name) = ctx.client.call(addr, None, &Request::Ping).await?;
    let Response::Pong(hello) = resp else {
        return Err(Error::Transport("peer answered with an unexpected message".into()));
    };
    if hello.device.id != signer {
        return Err(Error::Security("peer's hello does not match its signing key".into()));
    }
    if signer == ctx.local_id {
        return Err(Error::Config("that address is this device".into()));
    }
    record_hello(ctx, &hello, &host, port)?;
    ctx.db.upsert_peer(&signer, &host, port, "static")?;
    ctx.db.mark_peer_online(&signer, now())?;
    Ok(hello)
}

fn peer_for(ctx: &SyncContext, device_id: &str) -> Result<(PeerRow, String)> {
    let peer = ctx
        .db
        .get_peer(device_id)?
        .ok_or_else(|| Error::NotFound(format!("peer {device_id}")))?;
    if !peer.trusted {
        return Err(Error::Security(
            "peer is not in the trusted-device list (use `daemonone trust add`)".into(),
        ));
    }
    if peer.address.is_empty() || peer.port == 0 {
        return Err(Error::Transport(
            "no network address known for this peer yet (not discovered; try `daemonone peers add`)".into(),
        ));
    }
    let addr = hostport(&peer.address, peer.port);
    Ok((peer, addr))
}

/// Pull `device_id`'s snapshot and reconcile it into the local registry.
/// Records timestamps and errors in `sync_state`; on failure the previously
/// stored (last-known) data stays untouched.
pub async fn sync_with_peer(ctx: &SyncContext, device_id: &str) -> Result<SyncReport> {
    let (peer, addr) = peer_for(ctx, device_id)?;
    let known = ctx.db.get_sync_state(device_id)?.and_then(|s| s.last_digest);
    ctx.db.begin_sync(device_id, now())?;

    let outcome: Result<SyncReport> = async {
        let (resp, signer, _) = ctx
            .client
            .call(&addr, Some(device_id), &Request::GetSnapshot { known_digest: known })
            .await?;
        match resp {
            Response::Snapshot(snap) => {
                let at = now();
                let items = apply_snapshot(&ctx.db, &signer, &snap, Some(&peer.address), Some(peer.port), at)?;
                ctx.db.record_sync_success(device_id, &snap.digest, items as i64, at)?;
                let _ = ctx.db.mark_peer_online(device_id, at);
                Ok::<SyncReport, Error>(SyncReport {
                    device_id: device_id.to_string(),
                    changed: snap.registry.is_some(),
                    items,
                })
            }
            Response::Error { code, message } => Err(Error::Transport(format!("peer refused: {code}: {message}"))),
            _ => Err(Error::Transport("peer answered with an unexpected message".into())),
        }
    }
    .await;

    if let Err(e) = &outcome {
        let _ = ctx.db.record_sync_error(device_id, &e.to_string(), now());
        debug!(peer = device_id, "sync failed: {e}");
    }
    outcome
}

/// Ask a trusted peer which tasks it allows.
pub async fn list_remote_tasks(ctx: &SyncContext, device_id: &str) -> Result<Vec<TaskDef>> {
    let (_peer, addr) = peer_for(ctx, device_id)?;
    match ctx.client.call(&addr, Some(device_id), &Request::ListTasks).await?.0 {
        Response::Tasks(t) => Ok(t),
        Response::Error { code, message } => Err(Error::Transport(format!("peer refused: {code}: {message}"))),
        _ => Err(Error::Transport("unexpected reply".into())),
    }
}

/// Request an allow-listed task on a trusted peer. Refusals by the peer
/// (not authorised, not on its allow-list, bad parameters) come back as a
/// `TaskResult` with status `rejected`; network problems are `Err`.
/// Every attempt is recorded in the local execution history.
pub async fn run_remote_task(ctx: &SyncContext, device_id: &str, req: TaskRequest) -> Result<TaskResult> {
    let (_peer, addr) = peer_for(ctx, device_id)?;
    let started = now();
    let call = ctx
        .client
        .call_with_timeout(&addr, Some(device_id), &Request::RunTask(req.clone()), ctx.task_call_timeout + Duration::from_secs(10))
        .await;

    let result = match call {
        Ok((Response::TaskResult(r), _, _)) => r,
        Ok((Response::Error { code, message }, _, _)) => {
            TaskResult::rejected(&req.task_id, format!("{code}: {message}"))
        }
        Ok(_) => TaskResult::rejected(&req.task_id, "unexpected reply from peer".into()),
        Err(e) => {
            record_outgoing(ctx, device_id, &req, started, "error", None, &e.to_string(), 0);
            return Err(e);
        }
    };
    record_outgoing(ctx, device_id, &req, started, &result.status, result.exit_code, &result.output, result.duration_ms);
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn record_outgoing(
    ctx: &SyncContext,
    target: &str,
    req: &TaskRequest,
    started: i64,
    status: &str,
    exit_code: Option<i32>,
    output: &str,
    duration_ms: u64,
) {
    let row = HistoryRow {
        id: 0,
        task_id: req.task_id.clone(),
        target_device_id: target.to_string(),
        requester_device_id: ctx.local_id.clone(),
        direction: "outgoing".into(),
        project: req.project.clone(),
        flags: serde_json::to_string(&req.flags).unwrap_or_else(|_| "[]".into()),
        status: status.to_string(),
        exit_code,
        output: output.to_string(),
        duration_ms: duration_ms as i64,
        started_at: started,
        finished_at: now(),
    };
    if let Err(e) = ctx.db.insert_history(&row) {
        warn!("could not record task history: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostport_formats_ipv4_ipv6_and_names() {
        assert_eq!(hostport("10.0.0.2", 7878), "10.0.0.2:7878");
        assert_eq!(hostport("fe80::1", 7878), "[fe80::1]:7878");
        assert_eq!(hostport("[::1]", 7878), "[::1]:7878");
        assert_eq!(hostport("box.local", 1), "box.local:1");
    }
}
