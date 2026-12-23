//! Background peer management: discovery events, heartbeats, offline and
//! reconnect detection, automatic synchronisation.

use std::sync::Arc;
use std::time::Duration;

use daemonone_core::model::{DeviceRow, DiscoveredPeer, DiscoveryEvent, PeerRow};
use daemonone_core::protocol::{Request, Response};
use daemonone_core::time::now;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use crate::ops::{add_static_peer, hostport, record_hello, sync_with_peer};
use crate::SyncContext;

#[derive(Debug, Clone)]
pub struct PeerParams {
    pub heartbeat: Duration,
    pub sync_interval_secs: i64,
    /// Consecutive failed heartbeats before a peer is declared offline.
    pub failure_threshold: u32,
    /// `host:port` peers to contact even without mDNS.
    pub static_peers: Vec<String>,
}

/// Run until `shutdown` changes. Consumes discovery events from `events`
/// (the channel may be closed, e.g. when mDNS is disabled).
pub async fn run_peer_manager(
    ctx: Arc<SyncContext>,
    params: PeerParams,
    mut events: mpsc::Receiver<DiscoveryEvent>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval(params.heartbeat);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut events_open = true;

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            ev = events.recv(), if events_open => match ev {
                Some(DiscoveryEvent::Found(p)) => on_found(&ctx, &params, p),
                Some(DiscoveryEvent::Lost { instance }) => on_lost(&ctx, &params, &instance),
                None => events_open = false,
            },
            _ = ticker.tick() => heartbeat_round(&ctx, &params).await,
        }
    }
    debug!("peer manager stopped");
}

fn on_found(ctx: &Arc<SyncContext>, params: &PeerParams, p: DiscoveredPeer) {
    if p.device_id == ctx.local_id {
        return;
    }
    let Some(addr) = p.addrs.first().cloned() else { return };
    let known = matches!(ctx.db.get_device(&p.device_id), Ok(Some(_)));
    if !known {
        // Placeholder built from an *unverified* announcement; the first signed
        // reply replaces these fields.
        let stub = DeviceRow {
            id: p.device_id.clone(),
            name: if p.name.is_empty() { "unknown".into() } else { p.name.clone() },
            hostname: String::new(),
            os: if p.os.is_empty() { "unknown".into() } else { p.os.clone() },
            os_version: String::new(),
            arch: String::new(),
            ip_address: Some(addr.clone()),
            daemon_port: Some(p.port),
            is_local: false,
            status: "unknown".into(),
            first_seen: now(),
            last_seen: now(),
            updated_at: now(),
        };
        if let Err(e) = ctx.db.upsert_device(&stub) {
            warn!("could not register discovered device: {e}");
            return;
        }
    }
    if let Err(e) = ctx.db.upsert_peer(&p.device_id, &addr, p.port, "mdns") {
        warn!("could not register discovered peer: {e}");
        return;
    }
    info!(peer = %short(&p.device_id), %addr, "peer announced via mDNS, verifying");
    spawn_check(ctx, params, &p.device_id);
}

fn on_lost(ctx: &Arc<SyncContext>, params: &PeerParams, instance: &str) {
    if instance.is_empty() {
        return;
    }
    if let Ok(peers) = ctx.db.list_peers() {
        for p in peers.into_iter().filter(|p| p.device_id.starts_with(instance)) {
            debug!(peer = %short(&p.device_id), "mDNS goodbye, verifying with a ping");
            spawn_check(ctx, params, &p.device_id);
        }
    }
}

fn spawn_check(ctx: &Arc<SyncContext>, params: &PeerParams, device_id: &str) {
    if let Ok(Some(peer)) = ctx.db.get_peer(device_id) {
        let (ctx, params) = (ctx.clone(), params.clone());
        tokio::spawn(async move { check_peer(&ctx, &params, peer).await });
    }
}

async fn heartbeat_round(ctx: &Arc<SyncContext>, params: &PeerParams) {
    // Contact configured static peers we do not know yet.
    for addr in &params.static_peers {
        let known = ctx
            .db
            .list_peers()
            .map(|ps| ps.iter().any(|p| hostport(&p.address, p.port) == *addr))
            .unwrap_or(false);
        if !known {
            match add_static_peer(ctx, addr).await {
                Ok(h) => info!(peer = %h.device.name, %addr, "static peer registered"),
                Err(e) => debug!(%addr, "static peer not reachable yet: {e}"),
            }
        }
    }

    let peers = match ctx.db.list_peers() {
        Ok(p) => p,
        Err(e) => {
            warn!("cannot list peers: {e}");
            return;
        }
    };
    let mut set = JoinSet::new();
    for peer in peers.into_iter().filter(|p| !p.address.is_empty() && p.port != 0) {
        let (ctx, params) = (ctx.clone(), params.clone());
        set.spawn(async move { check_peer(&ctx, &params, peer).await });
    }
    while set.join_next().await.is_some() {}
}

/// Ping one peer; update availability; (re)sync when it just came online or
/// its data is stale and we trust it.
async fn check_peer(ctx: &Arc<SyncContext>, params: &PeerParams, peer: PeerRow) {
    let addr = hostport(&peer.address, peer.port);
    let reply = ctx.client.call(&addr, Some(&peer.device_id), &Request::Ping).await;

    match reply {
        Ok((Response::Pong(hello), signer, _)) if hello.device.id == signer => {
            let t = now();
            let _ = record_hello(ctx, &hello, &peer.address, peer.port);
            let transitioned = ctx.db.mark_peer_online(&signer, t).unwrap_or(false);
            if transitioned {
                info!(peer = %hello.device.name, "peer is online");
            }
            if ctx.db.is_trusted(&signer).unwrap_or(false) {
                let stale = sync_due(ctx, &signer, params.sync_interval_secs, t);
                if transitioned || stale {
                    match sync_with_peer(ctx, &signer).await {
                        Ok(r) if r.changed => info!(peer = %hello.device.name, items = r.items, "registry synchronised"),
                        Ok(_) => debug!(peer = %hello.device.name, "registry unchanged"),
                        Err(e) => warn!(peer = %hello.device.name, "sync failed: {e}"),
                    }
                }
            }
        }
        other => {
            if let Err(e) = &other {
                debug!(peer = %short(&peer.device_id), "heartbeat failed: {e}");
            }
            match ctx.db.mark_peer_failure(&peer.device_id, params.failure_threshold, now()) {
                Ok(true) => warn!(peer = %short(&peer.device_id), "peer is offline; keeping last-known metadata"),
                Ok(false) => {}
                Err(e) => warn!("cannot record peer failure: {e}"),
            }
        }
    }
}

fn sync_due(ctx: &SyncContext, device_id: &str, interval_secs: i64, at: i64) -> bool {
    match ctx.db.get_sync_state(device_id) {
        Ok(Some(s)) => match (s.status.as_str(), s.last_success_at) {
            ("error", _) | (_, None) => true,
            (_, Some(ts)) => at - ts >= interval_secs,
        },
        _ => true,
    }
}

fn short(id: &str) -> &str {
    &id[..id.len().min(12)]
}
