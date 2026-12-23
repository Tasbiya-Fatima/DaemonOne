//! `daemonone-task-executor` — controlled execution of approved tasks.
//!
//! Safety model (there is deliberately **no** generic "run command" path):
//!
//! 1. The caller may only name a `task_id` from the local allow-list.
//! 2. The program and fixed arguments come from the allow-list, never from the request.
//! 3. The only caller-supplied extras are a registered project (looked up in the
//!    *local* registry, so it resolves to a path we found ourselves) and flags that
//!    exactly match the task's `allowed_flags`.
//! 4. The process is started directly (`Command::new(program).args(..)`), never
//!    through a shell, with stdin closed, a timeout and a capped output size.
//!
//! Caveat: build/test tasks run the *project's own* build scripts, so trust in a
//! peer implies trust in the code of the projects you registered.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use daemonone_core::config::Config;
use daemonone_core::model::{valid_task_id, TaskDef, TaskRequest, TaskResult};
use daemonone_core::{Error, Result};
use daemonone_storage::Db;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tracing::{info, warn};

const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_FLAGS: usize = 8;

const COMPOSE_FILES: [&str; 4] =
    ["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"];

fn builtin(id: &str, desc: &str, program: &str, args: &[&str], files: &[&str], flags: &[&str], timeout: u64) -> TaskDef {
    TaskDef {
        id: id.into(),
        description: desc.into(),
        program: program.into(),
        args: args.iter().map(|s| s.to_string()).collect(),
        requires_project: true,
        requires_files_any: files.iter().map(|s| s.to_string()).collect(),
        allowed_flags: flags.iter().map(|s| s.to_string()).collect(),
        timeout_secs: timeout,
    }
}

/// Built-in allow-list.
pub fn default_tasks() -> Vec<TaskDef> {
    vec![
        builtin("cargo-build", "Build a Rust project", "cargo", &["build"], &["Cargo.toml"], &["--release", "--locked", "--offline"], 1800),
        builtin("cargo-test", "Run a Rust project's tests", "cargo", &["test"], &["Cargo.toml"], &["--release", "--locked", "--offline", "--no-fail-fast"], 1800),
        builtin("cargo-check", "Type-check a Rust project", "cargo", &["check"], &["Cargo.toml"], &["--locked", "--offline"], 900),
        builtin("docker-compose-up", "Start a project's Docker Compose stack", "docker", &["compose", "up", "-d"], &COMPOSE_FILES, &["--build"], 900),
        builtin("docker-compose-down", "Stop a project's Docker Compose stack", "docker", &["compose", "down"], &COMPOSE_FILES, &[], 300),
        builtin("docker-compose-ps", "Show a project's Docker Compose containers", "docker", &["compose", "ps"], &COMPOSE_FILES, &[], 60),
    ]
}

/// Built-ins (if enabled) plus configured tasks; a configured task replaces a
/// built-in with the same id.
pub fn effective_tasks(cfg: &Config) -> Vec<TaskDef> {
    let mut tasks = if cfg.include_default_tasks { default_tasks() } else { vec![] };
    for t in &cfg.tasks {
        tasks.retain(|x| x.id != t.id);
        tasks.push(t.clone());
    }
    tasks.sort_by(|a, b| a.id.cmp(&b.id));
    tasks
}

/// A request that passed validation.
#[derive(Debug, Clone)]
pub struct ValidatedTask {
    pub def: TaskDef,
    pub cwd: Option<PathBuf>,
    pub args: Vec<String>,
}

pub struct TaskExecutor {
    db: Db,
    local_id: String,
    tasks: Vec<TaskDef>,
}

impl TaskExecutor {
    pub fn new(db: Db, local_id: String, tasks: Vec<TaskDef>) -> TaskExecutor {
        TaskExecutor { db, local_id, tasks }
    }

    pub fn tasks(&self) -> &[TaskDef] {
        &self.tasks
    }

    /// Validate `req` against the allow-list and local registry.
    pub fn validate(&self, req: &TaskRequest) -> Result<ValidatedTask> {
        let reject = |m: String| Err(Error::TaskRejected(m));

        if !valid_task_id(&req.task_id) {
            return reject("malformed task id".into());
        }
        let Some(def) = self.tasks.iter().find(|t| t.id == req.task_id) else {
            return reject(format!("task '{}' is not on the allow-list", req.task_id));
        };

        if req.flags.len() > MAX_FLAGS {
            return reject(format!("too many flags (max {MAX_FLAGS})"));
        }
        for f in &req.flags {
            if !def.allowed_flags.iter().any(|a| a == f) {
                return reject(format!("flag {f:?} is not allowed for task '{}'", def.id));
            }
        }

        let cwd = if def.requires_project {
            let Some(spec) = req.project.as_deref() else {
                return reject(format!("task '{}' requires a project", def.id));
            };
            if spec.is_empty() || spec.len() > 4096 || spec.contains('\0') {
                return reject("invalid project reference".into());
            }
            let projects = self.db.projects(Some(&self.local_id))?;
            let matches: Vec<_> = projects
                .iter()
                .filter(|h| h.item.name == spec || h.item.path == spec)
                .collect();
            let project = match matches.len() {
                0 => return reject(format!("'{spec}' is not a registered project on this device")),
                1 => matches[0],
                _ => return reject(format!("'{spec}' is ambiguous; use the full path")),
            };
            let dir = std::fs::canonicalize(&project.item.path)
                .map_err(|e| Error::TaskRejected(format!("project directory unavailable: {e}")))?;
            if !dir.is_dir() {
                return reject("project path is not a directory".into());
            }
            if !def.requires_files_any.is_empty()
                && !def.requires_files_any.iter().any(|f| dir.join(f).is_file())
            {
                return reject(format!(
                    "project lacks any of the required files: {}",
                    def.requires_files_any.join(", ")
                ));
            }
            Some(dir)
        } else {
            if req.project.is_some() {
                return reject(format!("task '{}' does not take a project", def.id));
            }
            None
        };

        let mut args = def.args.clone();
        args.extend(req.flags.iter().cloned());
        Ok(ValidatedTask { def: def.clone(), cwd, args })
    }

    /// Validate and run. Never panics; rejections become `status = "rejected"`.
    pub async fn run(&self, req: &TaskRequest) -> TaskResult {
        match self.validate(req) {
            Ok(v) => execute(v).await,
            Err(Error::TaskRejected(m)) => {
                warn!(task = %req.task_id, "task rejected: {m}");
                TaskResult::rejected(&req.task_id, m)
            }
            Err(e) => {
                warn!(task = %req.task_id, "task validation failed: {e}");
                let mut r = TaskResult::rejected(&req.task_id, e.to_string());
                r.status = "error".into();
                r
            }
        }
    }
}

/// Run an already validated task as a plain child process.
pub async fn execute(v: ValidatedTask) -> TaskResult {
    let started = Instant::now();
    let id = v.def.id.clone();
    info!(task = %id, program = %v.def.program, args = ?v.args, "executing task");

    let mut cmd = Command::new(&v.def.program);
    cmd.args(&v.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(cwd) = &v.cwd {
        cmd.current_dir(cwd);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return TaskResult {
                task_id: id,
                status: "error".into(),
                success: false,
                exit_code: None,
                output: String::new(),
                truncated: false,
                duration_ms: started.elapsed().as_millis() as u64,
                error: Some(format!("could not start '{}': {e}", v.def.program)),
            };
        }
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let limit = Duration::from_secs(v.def.timeout_secs.max(1));
    let work = async {
        let (out, err, status) = tokio::join!(
            read_capped(stdout, MAX_OUTPUT_BYTES),
            read_capped(stderr, MAX_OUTPUT_BYTES),
            child.wait()
        );
        (out, err, status)
    };
    let waited = tokio::time::timeout(limit, work).await;

    match waited {
        Ok(((out, out_trunc), (err, err_trunc), status)) => {
            let mut output = String::from_utf8_lossy(&out).to_string();
            if !err.is_empty() {
                if !output.is_empty() && !output.ends_with('\n') {
                    output.push('\n');
                }
                output.push_str("--- stderr ---\n");
                output.push_str(&String::from_utf8_lossy(&err));
            }
            let (code, ok, error) = match status {
                Ok(s) => (s.code(), s.success(), None),
                Err(e) => (None, false, Some(format!("wait failed: {e}"))),
            };
            TaskResult {
                task_id: id,
                status: if ok { "completed" } else { "failed" }.into(),
                success: ok,
                exit_code: code,
                output,
                truncated: out_trunc || err_trunc,
                duration_ms: started.elapsed().as_millis() as u64,
                error,
            }
        }
        Err(_) => {
            let _ = child.kill().await;
            TaskResult {
                task_id: id,
                status: "timeout".into(),
                success: false,
                exit_code: None,
                output: String::new(),
                truncated: false,
                duration_ms: started.elapsed().as_millis() as u64,
                error: Some(format!("timed out after {}s and was killed", limit.as_secs())),
            }
        }
    }
}

/// Read a pipe to the end, keeping at most `cap` bytes (the rest is drained and
/// discarded so the child never blocks on a full pipe).
async fn read_capped<R: AsyncRead + Unpin>(reader: Option<R>, cap: usize) -> (Vec<u8>, bool) {
    let Some(mut r) = reader else { return (vec![], false) };
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 4096];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = cap.saturating_sub(kept.len());
                if room > 0 {
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
                if n > room {
                    truncated = true;
                }
            }
        }
    }
    (kept, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use daemonone_core::model::{DeviceRow, ProjectMeta};

    const ME: &str = "local-device";

    fn setup(tasks: Vec<TaskDef>, project_dir: Option<&std::path::Path>) -> TaskExecutor {
        let db = Db::open_in_memory().unwrap();
        db.upsert_device(&DeviceRow {
            id: ME.into(),
            name: "me".into(),
            hostname: "".into(),
            os: "".into(),
            os_version: "".into(),
            arch: "".into(),
            ip_address: None,
            daemon_port: None,
            is_local: true,
            status: "online".into(),
            first_seen: 1,
            last_seen: 1,
            updated_at: 1,
        })
        .unwrap();
        if let Some(dir) = project_dir {
            db.replace_projects(
                ME,
                &[ProjectMeta { name: "demo".into(), path: dir.display().to_string(), updated_at: 1, ..Default::default() }],
            )
            .unwrap();
        }
        TaskExecutor::new(db, ME.into(), tasks)
    }

    fn req(id: &str, project: Option<&str>, flags: &[&str]) -> TaskRequest {
        TaskRequest {
            task_id: id.into(),
            project: project.map(|s| s.to_string()),
            flags: flags.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn rejects_unknown_and_malformed_tasks() {
        let ex = setup(default_tasks(), None);
        assert!(matches!(ex.validate(&req("rm-rf", None, &[])), Err(Error::TaskRejected(_))));
        assert!(matches!(ex.validate(&req("cargo-build; rm -rf /", None, &[])), Err(Error::TaskRejected(_))));
        assert!(matches!(ex.validate(&req("", None, &[])), Err(Error::TaskRejected(_))));
    }

    #[test]
    fn rejects_unlisted_flags_and_flag_injection() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "").unwrap();
        let ex = setup(default_tasks(), Some(tmp.path()));
        assert!(ex.validate(&req("cargo-build", Some("demo"), &["--release"])).is_ok());
        for bad in ["--config=build.rustc='sh'", "--release; ls", "-Zunstable-options", "--manifest-path=/etc/x"] {
            assert!(
                matches!(ex.validate(&req("cargo-build", Some("demo"), &[bad])), Err(Error::TaskRejected(_))),
                "flag {bad} must be rejected"
            );
        }
    }

    #[test]
    fn project_must_be_registered_locally() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "").unwrap();
        let ex = setup(default_tasks(), Some(tmp.path()));
        assert!(matches!(ex.validate(&req("cargo-build", Some("/etc"), &[])), Err(Error::TaskRejected(_))));
        assert!(matches!(ex.validate(&req("cargo-build", Some("../../etc"), &[])), Err(Error::TaskRejected(_))));
        assert!(matches!(ex.validate(&req("cargo-build", None, &[])), Err(Error::TaskRejected(_))));
        // by path works too
        let path = tmp.path().display().to_string();
        assert!(ex.validate(&req("cargo-build", Some(&path), &[])).is_ok());
    }

    #[test]
    fn required_files_are_checked() {
        let tmp = tempfile::tempdir().unwrap(); // no Cargo.toml
        let ex = setup(default_tasks(), Some(tmp.path()));
        assert!(matches!(ex.validate(&req("cargo-build", Some("demo"), &[])), Err(Error::TaskRejected(_))));
        assert!(matches!(ex.validate(&req("docker-compose-ps", Some("demo"), &[])), Err(Error::TaskRejected(_))));
    }

    #[test]
    fn config_tasks_override_builtins() {
        let mut cfg = Config::default();
        cfg.tasks.push(TaskDef {
            id: "cargo-build".into(),
            description: "custom".into(),
            program: "echo".into(),
            args: vec![],
            requires_project: false,
            requires_files_any: vec![],
            allowed_flags: vec![],
            timeout_secs: 5,
        });
        let tasks = effective_tasks(&cfg);
        assert_eq!(tasks.iter().filter(|t| t.id == "cargo-build").count(), 1);
        assert_eq!(tasks.iter().find(|t| t.id == "cargo-build").unwrap().program, "echo");
        cfg.include_default_tasks = false;
        assert_eq!(effective_tasks(&cfg).len(), 1);
    }

    #[cfg(unix)]
    fn simple(id: &str, program: &str, args: &[&str], timeout: u64) -> TaskDef {
        TaskDef {
            id: id.into(),
            description: "".into(),
            program: program.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            requires_project: false,
            requires_files_any: vec![],
            allowed_flags: vec![],
            timeout_secs: timeout,
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runs_allowed_task_without_a_shell() {
        // Shell metacharacters in args are passed literally, not interpreted.
        let ex = setup(vec![simple("echo-test", "echo", &["hello;", "echo", "injected", "$HOME"], 10)], None);
        let r = ex.run(&req("echo-test", None, &[])).await;
        assert_eq!(r.status, "completed");
        assert!(r.success);
        assert_eq!(r.exit_code, Some(0));
        assert_eq!(r.output.trim(), "hello; echo injected $HOME");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reports_failure_exit_code_and_stderr() {
        let ex = setup(vec![simple("fail", "sh", &["-c", "echo oops >&2; exit 3"], 10)], None);
        let r = ex.run(&req("fail", None, &[])).await;
        assert_eq!(r.status, "failed");
        assert_eq!(r.exit_code, Some(3));
        assert!(r.output.contains("oops"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_process() {
        let ex = setup(vec![simple("slow", "sleep", &["30"], 1)], None);
        let started = Instant::now();
        let r = ex.run(&req("slow", None, &[])).await;
        assert_eq!(r.status, "timeout");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_is_capped() {
        let ex = setup(vec![simple("big", "sh", &["-c", "head -c 300000 /dev/zero | tr '\\0' 'a'"], 20)], None);
        let r = ex.run(&req("big", None, &[])).await;
        assert!(r.truncated);
        assert!(r.output.len() <= MAX_OUTPUT_BYTES + 32);
        assert_eq!(r.exit_code, Some(0));
    }

    #[tokio::test]
    async fn missing_program_is_an_error_not_a_panic() {
        let ex = setup(vec![TaskDef {
            id: "nope".into(),
            description: "".into(),
            program: "definitely-not-a-real-program-xyz".into(),
            args: vec![],
            requires_project: false,
            requires_files_any: vec![],
            allowed_flags: vec![],
            timeout_secs: 5,
        }], None);
        let r = ex.run(&req("nope", None, &[])).await;
        assert_eq!(r.status, "error");
        assert!(r.error.is_some());
    }

    #[tokio::test]
    async fn rejected_run_returns_rejected_status() {
        let ex = setup(default_tasks(), None);
        let r = ex.run(&req("bash", None, &[])).await;
        assert_eq!(r.status, "rejected");
        assert!(!r.success);
    }
}
