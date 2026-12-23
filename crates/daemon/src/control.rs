//! Local control channel (127.0.0.1 only) used by `daemonone stop|status`.
//!
//! Line protocol: `<token> <COMMAND>\n` -> one reply line. The token is a
//! random secret stored (mode 0600) in the data directory, so only the local
//! user can control the daemon. Commands: `STATUS`, `SHUTDOWN`.

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream as StdTcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use daemonone_core::config::Config;
use daemonone_core::{Error, Result};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::net::TcpListener;
use tokio::sync::{watch, Notify};
use tracing::debug;

/// Blocking client (used by the CLI and dashboard).
pub fn query(cfg: &Config, command: &str) -> Result<String> {
    if cfg.control_port == 0 {
        return Err(Error::Config("control port is disabled".into()));
    }
    let token = std::fs::read_to_string(cfg.control_token_path())
        .map_err(|_| Error::NotFound("control token (daemon never started?)".into()))?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, cfg.control_port));
    let mut stream = StdTcpStream::connect_timeout(&addr, Duration::from_secs(1))
        .map_err(|e| Error::Transport(format!("daemon not reachable: {e}")))?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    stream.write_all(format!("{} {}\n", token.trim(), command).as_bytes())?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let line = line.trim().to_string();
    match line.strip_prefix("OK") {
        Some(rest) => Ok(rest.trim().to_string()),
        None => Err(Error::Transport(format!("daemon replied: {line}"))),
    }
}

/// `true` if a daemon answers on the control port.
pub fn is_running(cfg: &Config) -> bool {
    query(cfg, "STATUS").is_ok()
}

pub(crate) struct ControlInfo {
    pub device_id: String,
    pub started: Instant,
}

pub(crate) async fn serve(
    listener: TcpListener,
    token: String,
    info: ControlInfo,
    stop_requested: Arc<Notify>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                // Only one short line is expected.
                let mut reader = TokioBufReader::new(stream.take(512));
                let mut line = String::new();
                let read = tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line)).await;
                let mut stream = reader.into_inner().into_inner();
                let reply = match read {
                    Ok(Ok(n)) if n > 0 => match line.trim().split_once(' ') {
                        Some((t, cmd)) if t == token => match cmd.trim() {
                            "STATUS" => format!(
                                "OK running pid={} device={} uptime={}s",
                                std::process::id(),
                                info.device_id,
                                info.started.elapsed().as_secs()
                            ),
                            "SHUTDOWN" => {
                                stop_requested.notify_one();
                                "OK stopping".to_string()
                            }
                            _ => "ERR unknown command".to_string(),
                        },
                        _ => "ERR unauthorized".to_string(),
                    },
                    _ => "ERR bad request".to_string(),
                };
                debug!("control: {}", reply.split_whitespace().next().unwrap_or(""));
                let _ = stream.write_all(format!("{reply}\n").as_bytes()).await;
            }
        }
    }
}
