//! End-to-end test: two real daemons in one process, talking over TCP on
//! loopback (mDNS disabled; the peer is registered by address).
//!
//! Covers the scenarios of the specification: discovery/registration,
//! metadata exchange, cross-device search, resource info, offline detection,
//! last-known data, reconnection + reconciliation, approved task execution,
//! unauthorised rejection.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use daemonone_core::config::Config;
use daemonone_core::model::{SearchQuery, TaskDef, TaskRequest};
use daemonone_core::protocol::{Request, Response};
use daemonone_daemon::{start, DaemonHandle};
use daemonone_security::Identity;
use daemonone_sync::{add_static_peer, run_remote_task, sync_with_peer};
use daemonone_transport::Client;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn config(data: &Path, name: &str, port: u16, root: &Path) -> Config {
    let mut c = Config::default();
    c.device_name = Some(name.into());
    c.data_dir = data.to_path_buf();
    c.listen_addr = "127.0.0.1".into();
    c.listen_port = port;
    c.control_port = 0;
    c.enable_mdns = false;
    c.heartbeat_interval_secs = 1;
    c.sync_interval_secs = 1;
    c.peer_failure_threshold = 2;
    c.request_timeout_secs = 2;
    c.monitor_interval_secs = 1;
    c.registry_scan_interval_secs = 1;
    c.scan.roots = vec![root.to_path_buf()];
    c.scan.enable_docker = false;
    c.scan.service_probes = vec![];
    c.tasks.push(TaskDef {
        id: "echo-test".into(),
        description: "prints a greeting".into(),
        program: "echo".into(),
        args: vec!["hello-from-b".into()],
        requires_project: false,
        requires_files_any: vec![],
        allowed_flags: vec![],
        timeout_secs: 10,
    });
    c
}

fn make_repo(root: &Path, name: &str) {
    let repo = root.join(name);
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(repo.join("Cargo.toml"), "[package]\nname=\"x\"\nversion=\"0.1.0\"\n").unwrap();
}

async fn wait_until<F: FnMut() -> bool>(secs: u64, what: &str, mut f: F) {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("timed out waiting for: {what}");
}

fn search(a: &DaemonHandle, text: &str) -> Vec<daemonone_core::model::SearchHit> {
    a.db.search(&SearchQuery { text: text.into(), ..Default::default() }).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_devices_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let a_data = tmp.path().join("a-data");
    let b_data = tmp.path().join("b-data");
    let a_root = tmp.path().join("a-projects");
    let b_root = tmp.path().join("b-projects");
    fs::create_dir_all(&a_root).unwrap();
    fs::create_dir_all(&b_root).unwrap();
    make_repo(&a_root, "daemonone-dev");
    make_repo(&b_root, "billing-api");

    let (pa, pb) = (free_port(), free_port());
    let b = start(config(&b_data, "desktop", pb, &b_root)).await.unwrap();
    let a = start(config(&a_data, "laptop", pa, &a_root)).await.unwrap();
    let b_addr = format!("127.0.0.1:{pb}");

    // 1. A discovers/registers B (by address here; mDNS needs a real LAN).
    let hello = add_static_peer(&a.ctx, &b_addr).await.unwrap();
    assert_eq!(hello.device.id, b.device_id);
    assert_eq!(a.db.get_device(&b.device_id).unwrap().unwrap().status, "online");
    assert_eq!(a.db.list_devices().unwrap().len(), 2, "no duplicate devices");
    add_static_peer(&a.ctx, &b_addr).await.unwrap();
    assert_eq!(a.db.list_devices().unwrap().len(), 2, "re-registering must not duplicate");

    // Without trust nothing is exchanged.
    assert!(sync_with_peer(&a.ctx, &b.device_id).await.is_err());

    // Mutual trust (what `daemonone trust add` does on each machine).
    a.db.set_trust(&b.device_id, true).unwrap();
    b.db.set_trust(&a.device_id, true).unwrap();

    // 2 + 3. Metadata exchange; A finds B's project and sees where it lives.
    wait_until(15, "B's project visible on A", || {
        let _ = futures_block(sync_with_peer(&a.ctx, &b.device_id));
        search(&a, "billing-api").iter().any(|h| h.kind == "project" && h.device_id == b.device_id)
    })
    .await;
    let hit = search(&a, "billing-api").into_iter().find(|h| h.kind == "project").unwrap();
    assert_eq!(hit.device_name, "desktop");
    assert_eq!(hit.status, "online");
    assert!(hit.location.ends_with("billing-api"));
    // B must not see A's data unless it syncs from A; A's own project is local.
    assert!(search(&a, "daemonone-dev").iter().any(|h| h.device_id == a.device_id));

    // 4. B's CPU / RAM / disk as last reported.
    wait_until(15, "B's metrics on A", || {
        let _ = futures_block(sync_with_peer(&a.ctx, &b.device_id));
        a.db.latest_metric(&b.device_id).unwrap().map(|m| m.mem_total_bytes > 0).unwrap_or(false)
    })
    .await;

    // 9. Unauthorised requester is rejected (and recorded).
    let mallory = Client::new(Arc::new(Identity::generate()), "mallory".into(), Duration::from_secs(3), 120);
    let run = Request::RunTask(TaskRequest { task_id: "echo-test".into(), project: None, flags: vec![] });
    match mallory.call(&b_addr, Some(&b.device_id), &run).await.unwrap().0 {
        Response::Error { code, .. } => assert_eq!(code, "unauthorized"),
        other => panic!("unauthorised task must be refused, got {other:?}"),
    }
    match mallory.call(&b_addr, Some(&b.device_id), &Request::GetSnapshot { known_digest: None }).await.unwrap().0 {
        Response::Error { code, .. } => assert_eq!(code, "unauthorized"),
        other => panic!("unauthorised snapshot must be refused, got {other:?}"),
    }
    assert!(matches!(mallory.call(&b_addr, None, &Request::Ping).await.unwrap().0, Response::Pong(_)));
    let hist = b.db.list_history(20).unwrap();
    assert!(hist.iter().any(|h| h.status == "rejected" && h.direction == "incoming"));

    // 8. A requests an approved task from B.
    let ok = run_remote_task(&a.ctx, &b.device_id, TaskRequest { task_id: "echo-test".into(), project: None, flags: vec![] })
        .await
        .unwrap();
    assert_eq!(ok.status, "completed", "{ok:?}");
    assert_eq!(ok.exit_code, Some(0));
    assert!(ok.output.contains("hello-from-b"));

    // Trusted peers still cannot run anything outside the allow-list or inject flags.
    let bad = run_remote_task(&a.ctx, &b.device_id, TaskRequest { task_id: "bash".into(), project: None, flags: vec![] })
        .await
        .unwrap();
    assert_eq!(bad.status, "rejected");
    let inject = run_remote_task(
        &a.ctx,
        &b.device_id,
        TaskRequest { task_id: "cargo-build".into(), project: Some("billing-api".into()), flags: vec!["--config=x".into()] },
    )
    .await
    .unwrap();
    assert_eq!(inject.status, "rejected");
    let outgoing = a.db.list_history(20).unwrap();
    assert!(outgoing.iter().any(|h| h.direction == "outgoing" && h.status == "completed"));
    assert!(b.db.list_history(20).unwrap().iter().any(|h| h.direction == "incoming" && h.status == "completed"));

    // 5 + 6 + 10. B goes away: A marks it offline but keeps (and serves) the last-known data.
    b.stop().await;
    wait_until(20, "A marks B offline", || {
        a.db.get_device(&hello.device.id).unwrap().unwrap().status == "offline"
    })
    .await;
    let offline_hit = search(&a, "billing-api").into_iter().find(|h| h.kind == "project").unwrap();
    assert_eq!(offline_hit.status, "offline");
    assert!(a.db.latest_metric(&hello.device.id).unwrap().is_some(), "last-known metrics are kept");
    assert!(run_remote_task(&a.ctx, &hello.device.id, TaskRequest { task_id: "echo-test".into(), project: None, flags: vec![] })
        .await
        .is_err());

    // 7. B reconnects (same identity, new project appeared meanwhile) and A reconciles.
    make_repo(&b_root, "analytics");
    let b2 = start(config(&b_data, "desktop", pb, &b_root)).await.unwrap();
    assert_eq!(b2.device_id, hello.device.id, "identity is persistent");
    wait_until(25, "A sees B online again", || {
        a.db.get_device(&hello.device.id).unwrap().unwrap().status == "online"
    })
    .await;
    wait_until(25, "A receives B's updated metadata", || {
        search(&a, "analytics").iter().any(|h| h.kind == "project" && h.status == "online")
    })
    .await;
    let state = a.db.get_sync_state(&hello.device.id).unwrap().unwrap();
    assert_eq!(state.status, "ok");
    assert!(state.last_success_at.is_some());

    b2.stop().await;
    a.stop().await;
}

/// Run an async call from the sync closure used by `wait_until`.
fn futures_block<F: std::future::Future>(f: F) -> F::Output {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
}
