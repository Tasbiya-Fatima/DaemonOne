//! `daemonone-discovery` — zero-configuration peer discovery.
//!
//! Each daemon registers a `_daemonone._tcp.local.` DNS-SD service whose TXT
//! record carries its device id, name and OS, and browses for the same service
//! type. Resolved/removed services are forwarded as [`DiscoveryEvent`]s.
//!
//! mDNS data is **unauthenticated**: anything on the LAN can claim any id.
//! That is why the sync crate never trusts an announcement by itself; it
//! contacts the announced address and only accepts a peer that proves the id
//! with a signature.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use daemonone_core::model::{DeviceInfo, DiscoveredPeer, DiscoveryEvent};
use daemonone_core::{Error, Result};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::mpsc;
use tracing::{debug, info};

pub const SERVICE_TYPE: &str = "_daemonone._tcp.local.";

/// Keeps the mDNS responder and browser alive; drop or call `shutdown`.
pub struct DiscoveryHandle {
    daemon: ServiceDaemon,
    stop: Arc<AtomicBool>,
    fullname: String,
}

impl DiscoveryHandle {
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.daemon.unregister(&self.fullname);
        // Give the goodbye packet a moment to leave before stopping the daemon.
        std::thread::sleep(Duration::from_millis(150));
        let _ = self.daemon.shutdown();
    }
}

fn mdns_err(e: mdns_sd::Error) -> Error {
    Error::Transport(format!("mdns: {e}"))
}

/// DNS-SD instance name for a device: the first 16 hex chars of its id.
pub fn instance_name(device_id: &str) -> String {
    device_id.chars().take(16).collect()
}

fn sanitize_host(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
        .collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() { "daemonone-host".into() } else { s }
}

fn is_device_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Advertise this device and start browsing. Events are sent to `tx`.
pub fn start(
    local: &DeviceInfo,
    port: u16,
    advertise_ip: Option<&str>,
    tx: mpsc::Sender<DiscoveryEvent>,
) -> Result<DiscoveryHandle> {
    let daemon = ServiceDaemon::new().map_err(mdns_err)?;
    let instance = instance_name(&local.id);
    let host = format!("{}.local.", sanitize_host(&local.hostname));

    let mut props: HashMap<String, String> = HashMap::new();
    props.insert("id".into(), local.id.clone());
    props.insert("name".into(), local.name.clone());
    props.insert("os".into(), local.os.clone());
    props.insert("v".into(), local.version.clone());

    let info = match advertise_ip {
        Some(ip) => ServiceInfo::new(SERVICE_TYPE, &instance, &host, ip, port, props),
        None => ServiceInfo::new(SERVICE_TYPE, &instance, &host, "", port, props)
            .map(|i| i.enable_addr_auto()),
    }
    .map_err(mdns_err)?;
    let fullname = info.get_fullname().to_string();
    daemon.register(info).map_err(mdns_err)?;

    let receiver = daemon.browse(SERVICE_TYPE).map_err(mdns_err)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    let own_id = local.id.clone();

    std::thread::Builder::new()
        .name("daemonone-mdns".into())
        .spawn(move || {
            loop {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                match receiver.recv_timeout(Duration::from_millis(500)) {
                    Ok(ServiceEvent::ServiceResolved(info)) => {
                        let Some(id) = info.get_property_val_str("id").map(|s| s.to_string()) else {
                            continue;
                        };
                        if !is_device_id(&id) || id == own_id {
                            continue;
                        }
                        let name = info.get_property_val_str("name").unwrap_or("").to_string();
                        let os = info.get_property_val_str("os").unwrap_or("").to_string();
                        let mut addrs: Vec<String> =
                            info.get_addresses().iter().map(|a| a.to_string()).collect();
                        // IPv4 first: link-local IPv6 needs scope ids we don't track.
                        addrs.sort_by_key(|a| a.contains(':'));
                        if addrs.is_empty() {
                            continue;
                        }
                        debug!(%id, ?addrs, "mDNS peer resolved");
                        let peer = DiscoveredPeer { device_id: id, name, os, addrs, port: info.get_port() };
                        let _ = tx.blocking_send(DiscoveryEvent::Found(peer));
                    }
                    Ok(ServiceEvent::ServiceRemoved(_ty, fullname)) => {
                        let instance = fullname.split('.').next().unwrap_or("").to_string();
                        debug!(%instance, "mDNS peer removed");
                        let _ = tx.blocking_send(DiscoveryEvent::Lost { instance });
                    }
                    Ok(_) => {}
                    Err(flume::RecvTimeoutError::Timeout) => {}
                    Err(flume::RecvTimeoutError::Disconnected) => break,
                }
            }
            debug!("mDNS browse thread stopped");
        })
        .map_err(|e| Error::Transport(format!("cannot start mdns thread: {e}")))?;

    info!(instance = %instance, port, "mDNS advertising {}", SERVICE_TYPE);
    Ok(DiscoveryHandle { daemon, stop, fullname })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_and_host_names() {
        assert_eq!(instance_name(&"ab".repeat(32)), "abababababababab");
        assert_eq!(sanitize_host("My Laptop_2"), "My-Laptop-2");
        assert_eq!(sanitize_host("___"), "daemonone-host");
    }

    #[test]
    fn device_id_validation() {
        assert!(is_device_id(&"0f".repeat(32)));
        assert!(!is_device_id("short"));
        assert!(!is_device_id(&"zz".repeat(32)));
    }
}
