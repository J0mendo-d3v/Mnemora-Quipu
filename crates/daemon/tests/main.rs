//! Daemon lifecycle acceptance tests (task T12 / PA10 / D18 / D20).
//!
//! Each test drives the real `mnemora` binary; state lives in a temp dir.

mod common;

use std::fs;
use std::time::Duration;

use common::{Daemon, expect_ok};
use serde_json::Value;

/// (1) `/health` answers 200 with the contract shape and the applied schema
/// version (migration 008 = 8).
#[test]
fn health_reports_ok_and_schema_version_8() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let health = expect_ok(daemon.get("/health"));
    assert_eq!(health["ok"], Value::Bool(true));
    assert_eq!(health["schema_version"], Value::from(8));
    assert!(
        health["version"].as_str().is_some_and(|version| !version.is_empty()),
        "version literal: {health}"
    );

    let version = std::process::Command::new(common::BIN)
        .arg("--version")
        .output()
        .expect("run mnemora --version");
    assert!(version.status.success());
    assert!(
        String::from_utf8_lossy(&version.stdout).starts_with("mnemora "),
        "--version output: {version:?}"
    );
    let keys: std::collections::BTreeSet<&str> = health
        .as_object()
        .expect("health object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["ok", "schema_version", "version"].into_iter().collect(),
        "health exposes exactly the contract keys: {health}"
    );

    // A wrong method on a known path is 405, an unknown path is 404.
    let (status, body) = daemon.post("/health", serde_json::json!({}));
    assert_eq!(status, 405, "POST /health: {body}");
    let (status, body) = daemon.get("/nope");
    assert_eq!(status, 404, "GET /nope: {body}");
}

/// (2) `run` writes the pidfile, `stop` (CLI subprocess) removes it and the
/// daemon exits 0 with its lifecycle lines in the log.
#[test]
fn pidfile_and_cli_stop_remove_the_pidfile_and_exit_zero() {
    let temp = tempfile::tempdir().expect("temp dir");
    let mut daemon = Daemon::spawn(temp.path());

    let pid_path = temp.path().join("mnemora.pid");
    let log_path = temp.path().join("mnemora.log");
    assert!(pid_path.exists(), "pidfile written at {}", pid_path.display());
    let info: Value =
        serde_json::from_str(&fs::read_to_string(&pid_path).expect("read pidfile")).expect("pidfile JSON");
    assert_eq!(info["pid"].as_u64(), Some(u64::from(daemon.pid())));
    assert_eq!(info["port"].as_u64(), Some(u64::from(daemon.port)));
    assert_eq!(
        info["url"].as_str(),
        Some(format!("http://127.0.0.1:{}", daemon.port).as_str()),
        "self URL recorded for ps/stop probes"
    );

    // `ps` reads the pidfile and probes /health.
    let ps = std::process::Command::new(common::BIN)
        .arg("ps")
        .arg("--data-dir")
        .arg(&daemon.data_dir)
        .output()
        .expect("run mnemora ps");
    assert!(ps.status.success(), "ps: {ps:?}");
    let ps_out = String::from_utf8_lossy(&ps.stdout);
    assert!(ps_out.contains("running pid"), "ps output: {ps_out}");

    // `logs` prints the buffered lifecycle log.
    let logs = std::process::Command::new(common::BIN)
        .arg("logs")
        .arg("--data-dir")
        .arg(&daemon.data_dir)
        .output()
        .expect("run mnemora logs");
    assert!(logs.status.success(), "logs: {logs:?}");
    assert!(
        String::from_utf8_lossy(&logs.stdout).contains("listening on"),
        "logs output: {logs:?}"
    );

    // Single-instance enforcement: a second `run` on the same data dir sees a
    // healthy instance and refuses to start.
    let second = std::process::Command::new(common::BIN)
        .arg("run")
        .arg("--port")
        .arg("0")
        .arg("--data-dir")
        .arg(&daemon.data_dir)
        .output()
        .expect("run a second mnemora");
    assert!(!second.status.success(), "second instance refused: {second:?}");
    assert!(
        String::from_utf8_lossy(&second.stderr).contains("already running"),
        "second-instance diagnostic: {second:?}"
    );

    let output = daemon.stop_cli();
    assert!(
        output.status.success(),
        "stop failed: status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("stopped"),
        "stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );

    let exit = daemon
        .wait_exit(Duration::from_secs(10))
        .expect("daemon exited after a graceful stop");
    assert!(exit.success(), "graceful stop exits 0, got {exit}");
    assert!(!pid_path.exists(), "stop removed the pidfile");

    let log = fs::read_to_string(&log_path).expect("read the daemon log");
    assert!(log.contains("listening on"), "log: {log}");
    assert!(log.contains("stopped"), "log: {log}");
}

/// Runtime-file privacy rule (JD-B-002): the pidfile records pid, port, self URL
/// and database path and the log repeats those paths, so both are owner-only
/// (`0o600`) and a runtime directory this process created is `0o700`.
#[cfg(unix)]
#[test]
fn runtime_dir_and_state_files_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().expect("temp dir");
    // Does not exist yet: the daemon must create the runtime directory itself.
    let runtime = temp.path().join("runtime");
    let _daemon = Daemon::spawn_at(&runtime);

    let mode = |path: &std::path::Path| {
        fs::metadata(path)
            .unwrap_or_else(|error| panic!("metadata {}: {error}", path.display()))
            .permissions()
            .mode()
            & 0o777
    };
    let pid = runtime.join("mnemora.pid");
    let log = runtime.join("mnemora.log");
    assert_eq!(mode(&runtime), 0o700, "a runtime directory the daemon created is owner-only");
    assert_eq!(mode(&pid), 0o600, "the pidfile is owner-only");
    assert_eq!(mode(&log), 0o600, "the log is owner-only");
}

/// Runtime-file privacy rule (JD-B-002 with JD-A-001): a runtime directory that
/// already exists — a shared or root-provisioned one, the caller's own `$HOME` —
/// keeps its mode; the daemon narrows only what it created. The state files it
/// writes inside it are still owner-only.
#[cfg(unix)]
#[test]
fn pre_existing_runtime_dir_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().expect("temp dir");
    let runtime = temp.path().join("shared");
    fs::create_dir(&runtime).expect("pre-create the runtime dir");
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755)).expect("relax the runtime dir");

    let _daemon = Daemon::spawn_at(&runtime);

    let dir_mode =
        fs::metadata(&runtime).expect("runtime dir metadata").permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o755, "a pre-existing runtime directory keeps its mode");
    let pid = runtime.join("mnemora.pid");
    let pid_mode = fs::metadata(&pid).expect("pidfile metadata").permissions().mode() & 0o777;
    assert_eq!(pid_mode, 0o600, "the pidfile written inside it is still owner-only");
}
