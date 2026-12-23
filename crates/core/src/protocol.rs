//! Peer protocol messages. These are JSON bodies carried inside signed
//! envelopes (see the `security` and `transport` crates).

use serde::{Deserialize, Serialize};

use crate::model::{DeviceInfo, MetricSample, RegistryData, TaskDef, TaskRequest, TaskResult};

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum Request {
    /// Liveness + identity. Answered to any correctly signed sender.
    Ping,
    /// Pull metadata. Requires the sender to be trusted by the receiver.
    /// If `known_digest` equals the current registry digest the registry part
    /// of the reply is omitted.
    GetSnapshot { known_digest: Option<String> },
    /// List the receiver's task allow-list. Requires trust.
    ListTasks,
    /// Run an allow-listed task. Requires trust.
    RunTask(TaskRequest),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerHello {
    pub device: DeviceInfo,
    pub listen_port: u16,
    pub protocol: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub device: DeviceInfo,
    pub metrics: Option<MetricSample>,
    pub digest: String,
    /// `None` when the requester's `known_digest` is still current.
    pub registry: Option<RegistryData>,
    pub generated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum Response {
    Pong(PeerHello),
    Snapshot(Snapshot),
    Tasks(Vec<TaskDef>),
    TaskResult(TaskResult),
    Error { code: String, message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip() {
        let r = Request::RunTask(TaskRequest {
            task_id: "cargo-build".into(),
            project: Some("demo".into()),
            flags: vec!["--release".into()],
        });
        let s = serde_json::to_string(&r).unwrap();
        match serde_json::from_str::<Request>(&s).unwrap() {
            Request::RunTask(t) => assert_eq!(t.task_id, "cargo-build"),
            _ => panic!("wrong variant"),
        }
        let s = serde_json::to_string(&Request::Ping).unwrap();
        assert!(matches!(serde_json::from_str::<Request>(&s).unwrap(), Request::Ping));
    }

    #[test]
    fn unknown_request_is_rejected() {
        assert!(serde_json::from_str::<Request>(r#"{"type":"Shell","data":"ls"}"#).is_err());
    }
}
