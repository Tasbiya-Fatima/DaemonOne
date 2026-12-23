//! Service layer: probe well-known local ports and list Docker containers.

use std::time::Duration;

use daemonone_core::config::ScanConfig;
use daemonone_core::model::ServiceMeta;
use daemonone_core::time::now;
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::time::timeout;
use tracing::debug;

/// Is something listening on `127.0.0.1:port`?
pub async fn probe_port(port: u16) -> bool {
    matches!(
        timeout(Duration::from_millis(300), TcpStream::connect(("127.0.0.1", port))).await,
        Ok(Ok(_))
    )
}

/// Collect port-probe services and Docker containers.
///
/// Port services are only *created* once seen running; services seen before
/// (`previous`) that no longer answer are kept with status `stopped`, so a
/// machine without PostgreSQL never claims to host it.
pub async fn collect_services(cfg: &ScanConfig, previous: &[ServiceMeta]) -> Vec<ServiceMeta> {
    let stamp = now();
    let mut out: Vec<ServiceMeta> = Vec::new();

    for probe in &cfg.service_probes {
        let running = probe_port(probe.port).await;
        let was_known = previous.iter().any(|p| p.source == "port" && p.name == probe.name);
        if running || was_known {
            out.push(ServiceMeta {
                name: probe.name.clone(),
                kind: probe.kind.clone(),
                source: "port".into(),
                port: Some(probe.port),
                status: if running { "running" } else { "stopped" }.into(),
                detail: format!("tcp/{}", probe.port),
                updated_at: stamp,
            });
        }
    }

    if cfg.enable_docker {
        out.extend(collect_docker(stamp).await);
    }
    out
}

/// `docker ps -a`; returns nothing if Docker is missing, stopped or slow.
pub async fn collect_docker(stamp: i64) -> Vec<ServiceMeta> {
    let mut cmd = Command::new("docker");
    cmd.args(["ps", "-a", "--format", "{{json .}}"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let result = timeout(Duration::from_secs(5), cmd.output()).await;
    match result {
        Ok(Ok(out)) if out.status.success() => {
            parse_docker_ps(&String::from_utf8_lossy(&out.stdout), stamp)
        }
        Ok(Ok(out)) => {
            debug!("docker ps failed: {}", String::from_utf8_lossy(&out.stderr).trim());
            vec![]
        }
        Ok(Err(e)) => {
            debug!("docker not available: {e}");
            vec![]
        }
        Err(_) => {
            debug!("docker ps timed out");
            vec![]
        }
    }
}

/// Parse the line-delimited JSON printed by `docker ps --format '{{json .}}'`.
pub fn parse_docker_ps(text: &str, stamp: i64) -> Vec<ServiceMeta> {
    let mut out = vec![];
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let get = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let name = get("Names");
        if name.is_empty() {
            continue;
        }
        let image = get("Image");
        let ports = get("Ports");
        let state = get("State");
        let status_text = get("Status");

        let mut detail = format!("{image} | {status_text}");
        let lower = image.to_ascii_lowercase();
        for (needle, label) in [("postgres", "PostgreSQL"), ("mysql", "MySQL"), ("mariadb", "MySQL"), ("redis", "Redis")] {
            if lower.contains(needle) {
                detail.push_str(&format!(" | {label}"));
                break;
            }
        }
        if !ports.is_empty() {
            detail.push_str(&format!(" | {ports}"));
        }
        out.push(ServiceMeta {
            name,
            kind: "docker".into(),
            source: "docker".into(),
            port: host_port(&ports),
            status: if state == "running" { "running" } else { "stopped" }.into(),
            detail,
            updated_at: stamp,
        });
    }
    out
}

/// First published host port in strings like `0.0.0.0:5432->5432/tcp, :::5432->5432/tcp`.
fn host_port(ports: &str) -> Option<u16> {
    for seg in ports.split(',') {
        if let Some((left, _)) = seg.split_once("->") {
            if let Some(p) = left.rsplit(':').next().and_then(|x| x.trim().parse::<u16>().ok()) {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use daemonone_core::config::ServiceProbe;

    #[test]
    fn parses_docker_output() {
        let text = r#"{"Names":"db","Image":"postgres:16","State":"running","Status":"Up 2 hours","Ports":"0.0.0.0:5432->5432/tcp, :::5432->5432/tcp"}
{"Names":"cache","Image":"redis:7","State":"exited","Status":"Exited (0) 3 days ago","Ports":""}
not json
"#;
        let s = parse_docker_ps(text, 42);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].name, "db");
        assert_eq!(s[0].port, Some(5432));
        assert_eq!(s[0].status, "running");
        assert!(s[0].detail.contains("PostgreSQL"));
        assert_eq!(s[1].status, "stopped");
        assert_eq!(s[1].port, None);
        assert!(s[1].detail.contains("Redis"));
    }

    #[tokio::test]
    async fn port_probe_detects_listener_and_stop() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let cfg = ScanConfig {
            enable_docker: false,
            service_probes: vec![ServiceProbe { name: "Test DB".into(), kind: "database".into(), port }],
            ..ScanConfig::default()
        };
        let first = collect_services(&cfg, &[]).await;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].status, "running");

        drop(listener);
        let second = collect_services(&cfg, &first).await;
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].status, "stopped");

        // never seen + not running => not reported at all
        assert!(collect_services(&cfg, &[]).await.is_empty());
    }
}
