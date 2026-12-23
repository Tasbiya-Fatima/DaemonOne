//! Server-side request handling: authorization decisions live here.

use std::sync::Arc;

use async_trait::async_trait;
use daemonone_core::model::{HistoryRow, TaskRequest, TaskResult};
use daemonone_core::protocol::{PeerHello, Request, Response, PROTOCOL_VERSION};
use daemonone_core::time::now;
use daemonone_storage::Db;
use daemonone_sync::build_snapshot;
use daemonone_task_executor::TaskExecutor;
use daemonone_transport::{RequestHandler, VerifiedSender};
use tracing::{info, warn};

pub struct DaemonHandler {
    pub db: Db,
    pub local_id: String,
    pub listen_port: u16,
    pub executor: Arc<TaskExecutor>,
}

fn error(code: &str, message: impl Into<String>) -> Response {
    Response::Error { code: code.into(), message: message.into() }
}

impl DaemonHandler {
    fn is_trusted(&self, sender: &VerifiedSender) -> bool {
        self.db.is_trusted(&sender.device_id).unwrap_or(false)
    }

    fn hello(&self) -> Response {
        match self.db.get_device(&self.local_id) {
            Ok(Some(d)) => Response::Pong(PeerHello {
                device: d.to_info(env!("CARGO_PKG_VERSION")),
                listen_port: self.listen_port,
                protocol: PROTOCOL_VERSION,
            }),
            _ => error("internal", "local device not registered"),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_incoming(
        &self,
        sender: &VerifiedSender,
        req: &TaskRequest,
        started: i64,
        status: &str,
        exit_code: Option<i32>,
        output: &str,
        duration_ms: u64,
    ) {
        let row = HistoryRow {
            id: 0,
            task_id: req.task_id.chars().take(64).collect(),
            target_device_id: self.local_id.clone(),
            requester_device_id: sender.device_id.clone(),
            direction: "incoming".into(),
            project: req.project.clone(),
            flags: serde_json::to_string(&req.flags).unwrap_or_else(|_| "[]".into()),
            status: status.to_string(),
            exit_code,
            output: output.to_string(),
            duration_ms: duration_ms as i64,
            started_at: started,
            finished_at: now(),
        };
        if let Err(e) = self.db.insert_history(&row) {
            warn!("could not record task history: {e}");
        }
    }
}

#[async_trait]
impl RequestHandler for DaemonHandler {
    async fn handle(&self, sender: &VerifiedSender, request: Request) -> Response {
        match request {
            // Identity only; safe to answer for any authenticated sender.
            Request::Ping => self.hello(),

            Request::GetSnapshot { known_digest } => {
                if !self.is_trusted(sender) {
                    warn!(peer = %sender.name, addr = %sender.addr, "snapshot refused: sender is not trusted");
                    return error("unauthorized", "sender is not in this device's trusted-device list");
                }
                match build_snapshot(&self.db, &self.local_id, known_digest.as_deref()) {
                    Ok(s) => Response::Snapshot(s),
                    Err(e) => error("internal", e.to_string()),
                }
            }

            Request::ListTasks => {
                if !self.is_trusted(sender) {
                    return error("unauthorized", "sender is not in this device's trusted-device list");
                }
                Response::Tasks(self.executor.tasks().to_vec())
            }

            Request::RunTask(req) => {
                let started = now();
                if !self.is_trusted(sender) {
                    warn!(
                        peer = %sender.name, id = %sender.device_id, addr = %sender.addr,
                        task = %req.task_id, "task request REFUSED: sender is not trusted"
                    );
                    self.record_incoming(sender, &req, started, "rejected", None, "unauthorized sender", 0);
                    return error("unauthorized", "sender is not in this device's trusted-device list");
                }
                info!(peer = %sender.name, task = %req.task_id, "task requested by trusted peer");
                let result: TaskResult = self.executor.run(&req).await;
                let detail = match (&result.error, result.output.is_empty()) {
                    (Some(e), true) => e.clone(),
                    (Some(e), false) => format!("{e}\n{}", result.output),
                    (None, _) => result.output.clone(),
                };
                self.record_incoming(sender, &req, started, &result.status, result.exit_code, &detail, result.duration_ms);
                Response::TaskResult(result)
            }
        }
    }
}
