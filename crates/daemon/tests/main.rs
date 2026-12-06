//! Daemon lifecycle acceptance tests (task T12 / PA10 / D18 / D20).
//!
//! Each test drives the real `mnemora` binary; state lives in a temp dir.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use common::{Daemon, expect_ok};
use engine::store::Store;
use engine::store::scope_bindings::find_binding;
use rusqlite::params;
use serde_json::Value;

/// (1) `/health` answers 200 with the contract shape and the applied schema
/// version (migration 017 = 17).
#[test]
fn health_reports_ok_and_schema_version_17() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let health = expect_ok(daemon.get("/health"));
    assert_eq!(health["ok"], Value::Bool(true));
    assert_eq!(health["schema_version"], Value::from(17));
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

/// (17) `mnemora doctor` builds the same payload as `GET /doctor` locally:
/// exit 0 on a healthy store, one readable line per check, `--json` raw.
#[test]
fn doctor_cli_reports_ok_and_exits_zero() {
    let temp = tempfile::tempdir().expect("temp dir");
    let data_dir = temp.path().join("data");

    let output = std::process::Command::new(common::BIN)
        .arg("doctor")
        .arg("--data-dir")
        .arg(&data_dir)
        .output()
        .expect("run mnemora doctor");
    assert!(
        output.status.success(),
        "healthy doctor exits 0: status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("doctor: ok"), "summary header: {stdout}");
    for check in [
        "db_integrity",
        "migrations",
        "stale_lock",
        "orphan_refs",
        "stuck_jobs",
        "changelog_parse",
        "engram",
        "context7",
        "disk",
    ] {
        assert!(stdout.contains(check), "check {check} listed: {stdout}");
    }

    let json = std::process::Command::new(common::BIN)
        .arg("doctor")
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("--json")
        .output()
        .expect("run mnemora doctor --json");
    assert!(json.status.success(), "healthy --json exits 0: {json:?}");
    let payload: Value =
        serde_json::from_slice(&json.stdout).expect("`--json` prints the raw payload");
    assert_eq!(payload["ok"], Value::Bool(true), "{payload}");
    assert_eq!(
        payload["checks"].as_array().map(Vec::len),
        Some(9),
        "{payload}"
    );
}

/// (18) A `fail` check (a schema newer than this binary) makes `mnemora doctor`
/// exit non-zero, with the same verdict in the readable and the `--json` path.
#[test]
fn doctor_cli_exits_nonzero_when_a_check_fails() {
    let temp = tempfile::tempdir().expect("temp dir");
    let data_dir = temp.path().join("data");
    let db_path = data_dir.join("mnemora.db");

    // A migrated store, then a version this binary does not know: the exact
    // "binary downgraded below its database" failure the migrations check is
    // for (`Store::open` takes the fast path and leaves the row alone).
    let store = engine::store::Store::open(&db_path).expect("open the fixture store");
    store
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO mq_schema_migrations (version, name) VALUES (999, '999_future')",
                [],
            )
        })
        .expect("record a newer schema version");
    store.close().expect("close the fixture store");

    let output = std::process::Command::new(common::BIN)
        .arg("doctor")
        .arg("--data-dir")
        .arg(&data_dir)
        .output()
        .expect("run mnemora doctor");
    assert!(
        !output.status.success(),
        "a failing check must exit non-zero: {output:?}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("FAILED"), "summary verdict: {stdout}");
    assert!(
        stdout.contains("fail  migrations"),
        "the failing check is named: {stdout}"
    );
    assert!(
        stdout.contains("db_integrity"),
        "every other check still runs: {stdout}"
    );

    let json = std::process::Command::new(common::BIN)
        .arg("doctor")
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("--json")
        .output()
        .expect("run mnemora doctor --json");
    assert!(!json.status.success(), "the JSON path exits non-zero too: {json:?}");
    let payload: Value = serde_json::from_slice(&json.stdout).expect("payload JSON");
    assert_eq!(payload["ok"], Value::Bool(false), "{payload}");
    let migrations = payload["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["name"] == "migrations")
        .expect("migrations check")
        .clone();
    assert_eq!(migrations["status"], "fail", "{migrations}");
}

/// A canonical scope id for the binding tests (`<project>@<8 lowercase hex>`).
const BIND_SCOPE: &str = "bindtest@0123abcd";
/// A second canonical scope id, used for the `--force` rebind.
const BIND_SCOPE_OTHER: &str = "otherscope@feedbeef";
/// The Engram project both scopes fight over.
const ENGRAM_PROJECT: &str = "engram-project";

/// One scope row through the store's write channel.
fn seed_scope(store: &Store) -> i64 {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_scopes (owner_user_id, visibility_policy, sync_policy)
                 VALUES (?1, ?2, ?3)",
                params!["user-a", "private", "local"],
            )?;
            tx.query_row("SELECT last_insert_rowid()", [], |row| row.get::<_, i64>(0))
        })
        .expect("seed a scope")
}

/// `mnemora <args> --data-dir <dir>`: the CLI form these tests drive.
fn mnemora(data_dir: &Path, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(common::BIN);
    for arg in args {
        command.arg(arg);
    }
    command
        .arg("--data-dir")
        .arg(data_dir)
        .output()
        .expect("run mnemora")
}

/// `<db>-wal` / `<db>-shm`: the journal sidecars SQLite keeps beside the file.
fn sidecar(db_path: &Path, suffix: &str) -> PathBuf {
    let mut name = db_path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// A backup fixture: one scope row in its own data dir, copied to `target`.
fn backup_fixture(root: &Path, target: &Path) {
    let source_dir = root.join("source-data");
    let store = Store::open(source_dir.join("mnemora.db")).expect("open the fixture store");
    seed_scope(&store);
    store.close().expect("close the fixture store");
    let output = mnemora(&source_dir, &["backup", target.to_str().expect("utf8 temp path")]);
    assert!(output.status.success(), "backup fixture: {output:?}");
}

/// R4 (S12) `mnemora backup`: the `VACUUM INTO` copy is verifiable and carries
/// the source content; an existing file is refused unless `--force` says to
/// replace it.
#[test]
fn backup_writes_a_verified_copy_and_refuses_an_existing_file_without_force() {
    let temp = tempfile::tempdir().expect("temp dir");
    let data_dir = temp.path().join("data");
    let store = Store::open(data_dir.join("mnemora.db")).expect("open the fixture store");
    let scope_id = seed_scope(&store);
    store.close().expect("close the fixture store");

    let target = temp.path().join("backups").join("mnemora-backup.db");
    fs::create_dir_all(target.parent().expect("backup parent")).expect("create the backup dir");
    let path = target.to_str().expect("utf8 temp path");

    let output = mnemora(&data_dir, &["backup", path]);
    assert!(output.status.success(), "backup: {output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("backup:"), "the command reports the copy: {stdout}");
    let report = engine::store::backup::verify(&target).expect("the written copy verifies");
    assert_eq!(report.integrity, "ok", "{report:?}");

    // The copy is a real database with the source row (not just a valid file).
    let copy = Store::open(&target).expect("open the copy");
    let copied: i64 = copy
        .read(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM mq_scopes WHERE id = ?1",
                [scope_id],
                |row| row.get(0),
            )
        })
        .expect("count the copied scope");
    assert_eq!(copied, 1, "the copy holds the seeded scope {scope_id}");
    copy.close().expect("close the copy");
    let before = fs::read(&target).expect("read the copy");

    let refused = mnemora(&data_dir, &["backup", path]);
    assert!(!refused.status.success(), "an existing file is refused: {refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("already exists") && stderr.contains("--force"),
        "the refusal names the file and the flag: {stderr}"
    );
    assert_eq!(
        fs::read(&target).expect("read the copy"),
        before,
        "the refusal left the existing backup alone"
    );

    let forced = mnemora(&data_dir, &["backup", path, "--force"]);
    assert!(forced.status.success(), "backup --force: {forced:?}");
    engine::store::backup::verify(&target).expect("the forced copy verifies");
}

/// R4 (S12) `mnemora restore`: the database of a running daemon is refused —
/// the pidfile names the daemon that owns that data directory — and the refusal
/// installs nothing. The daemon binds an ephemeral port, so the rule follows the
/// pidfile rather than any fixed port.
#[test]
fn restore_refuses_while_the_data_dir_daemon_answers() {
    let temp = tempfile::tempdir().expect("temp dir");
    let target = temp.path().join("backup.db");
    backup_fixture(temp.path(), &target);

    // A real daemon serving (and owning) the install the restore would replace.
    let daemon = Daemon::spawn_at(&temp.path().join("runtime"));
    assert!(
        daemon.home.join("mnemora.pid").exists(),
        "the daemon records itself in the pidfile the refusal follows"
    );
    let db_path = daemon.data_dir.join("mnemora.db");
    let before = fs::read(&db_path).expect("read the live database");

    let output = mnemora(
        &daemon.data_dir,
        &["restore", target.to_str().expect("utf8 temp path"), "--yes"],
    );
    assert!(
        !output.status.success(),
        "a running daemon refuses the restore: {output:?}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("stop the daemon first"),
        "the refusal says what to do: {stderr}"
    );
    assert!(
        stderr.contains(&daemon.home.join("mnemora.pid").display().to_string()),
        "the refusal names the pidfile it followed: {stderr}"
    );
    assert_eq!(
        fs::read(&db_path).expect("read the live database"),
        before,
        "the refusal installed nothing"
    );
}

/// R4 (S12) `mnemora restore --verify-only`: the report lines, and no write to
/// the install it would have replaced.
#[test]
fn restore_verify_only_reports_the_backup_and_leaves_the_install_alone() {
    let temp = tempfile::tempdir().expect("temp dir");
    let target = temp.path().join("backup.db");
    backup_fixture(temp.path(), &target);

    let data_dir = temp.path().join("data");
    let db_path = data_dir.join("mnemora.db");
    let store = Store::open(&db_path).expect("open the install");
    seed_scope(&store);
    seed_scope(&store);
    store.close().expect("close the install");
    let before = fs::read(&db_path).expect("read the install");

    let output = mnemora(
        &data_dir,
        &["restore", target.to_str().expect("utf8 temp path"), "--verify-only"],
    );
    assert!(output.status.success(), "verify-only: {output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report = engine::store::backup::verify(&target).expect("the backup verifies");
    for line in [
        format!("backup: {}", target.display()),
        format!("bytes: {}", report.bytes),
        "integrity: ok".to_owned(),
        format!("schema_version: {}", report.schema_version),
        format!("tables: {}/{}", report.tables.len(), report.tables.len()),
    ] {
        assert!(stdout.contains(&line), "report line {line:?} in: {stdout}");
    }
    assert_eq!(
        fs::read(&db_path).expect("read the install"),
        before,
        "--verify-only never writes to the install"
    );
}

/// R4 (S12) `mnemora restore`: a data dir with no database is the wrong
/// install, and the refusal names the file it looked for.
#[test]
fn restore_refuses_a_wrong_install() {
    let temp = tempfile::tempdir().expect("temp dir");
    let target = temp.path().join("backup.db");
    backup_fixture(temp.path(), &target);

    let data_dir = temp.path().join("not-a-mnemora-install");
    let output = mnemora(
        &data_dir,
        &["restore", target.to_str().expect("utf8 temp path"), "--yes"],
    );
    assert!(!output.status.success(), "a wrong install is refused: {output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no mnemora database"),
        "the refusal names the missing database: {stderr}"
    );
    assert!(
        stderr.contains(&data_dir.join("mnemora.db").display().to_string()),
        "the refusal names the path it checked: {stderr}"
    );
    assert!(
        !data_dir.join("mnemora.db").exists(),
        "the refusal created nothing"
    );
}

/// R4 (S12) `mnemora restore`: the overwrite needs an explicit `--yes`, and an
/// accepted restore installs the backup, dropping the stale journal sidecars of
/// the database it replaced.
#[test]
fn restore_requires_yes_and_then_installs_the_backup() {
    let temp = tempfile::tempdir().expect("temp dir");
    let target = temp.path().join("backup.db");
    backup_fixture(temp.path(), &target);
    let path = target.to_str().expect("utf8 temp path");

    let data_dir = temp.path().join("data");
    let db_path = data_dir.join("mnemora.db");
    let store = Store::open(&db_path).expect("open the install");
    seed_scope(&store);
    seed_scope(&store);
    store.close().expect("close the install");
    let before = fs::read(&db_path).expect("read the install");

    let refused = mnemora(&data_dir, &["restore", path]);
    assert!(!refused.status.success(), "without --yes nothing is replaced: {refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("--yes"), "the refusal names the flag: {stderr}");
    assert_eq!(
        fs::read(&db_path).expect("read the install"),
        before,
        "the refusal installed nothing"
    );

    // A killed daemon can leave its journal sidecars behind; installing a fresh
    // database next to them would pair the backup with a foreign journal.
    for suffix in ["-wal", "-shm"] {
        fs::write(sidecar(&db_path, suffix), b"stale journal").expect("plant a stale sidecar");
    }

    let installed = mnemora(&data_dir, &["restore", path, "--yes"]);
    assert!(installed.status.success(), "restore --yes: {installed:?}");
    assert!(
        String::from_utf8_lossy(&installed.stdout).contains("restored"),
        "the command reports the install: {installed:?}"
    );
    for suffix in ["-wal", "-shm"] {
        assert!(
            !sidecar(&db_path, suffix).exists(),
            "the stale {suffix} sidecar is removed on install"
        );
    }

    // Privacy (JD-B-002): the installed database is owner-only, exactly like the
    // one the store creates — not whatever mode the backup file carried.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = fs::metadata(&db_path)
            .expect("installed database metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the installed database is owner-only");
    }

    // The installed database is the backup's content, not the two scopes it had.
    let restored = Store::open(&db_path).expect("the installed database opens");
    let scopes: i64 = restored
        .read(|conn| conn.query_row("SELECT COUNT(*) FROM mq_scopes", [], |row| row.get(0)))
        .expect("count the installed scopes");
    assert_eq!(scopes, 1, "the install carries the backup's single scope");
    restored.close().expect("close the installed store");
}

/// S17 `mnemora bind-scope`: the human-curated writer for `mq_scope_bindings`.
///
/// The refusals come in the documented order: an unusable request never touches
/// the store (no `--project`, a non-canonical scope id in the S10 shape), and a
/// write against a data directory whose daemon answers is refused by the same
/// pidfile probe `restore` uses — the store is single-writer SQLite.
#[test]
fn bind_scope_refuses_a_missing_project_a_bad_scope_and_a_running_daemon() {
    let temp = tempfile::tempdir().expect("temp dir");
    let data_dir = temp.path().join("data");
    Store::open(data_dir.join("mnemora.db"))
        .expect("open the install")
        .close()
        .expect("close the install");

    let missing = mnemora(&data_dir, &["bind-scope", BIND_SCOPE]);
    assert!(
        !missing.status.success(),
        "`bind-scope` without --project is refused: {missing:?}"
    );
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(
        stderr.contains("--project") && stderr.contains("bind-scope"),
        "the refusal names the command and the missing flag: {stderr}"
    );

    let empty_project = mnemora(&data_dir, &["bind-scope", BIND_SCOPE, "--project", ""]);
    assert!(
        !empty_project.status.success(),
        "an empty Engram project name is refused (D15 fail-closed): {empty_project:?}"
    );
    assert!(
        String::from_utf8_lossy(&empty_project.stderr).contains("--project"),
        "the refusal names the flag: {empty_project:?}"
    );

    let bad_scope = mnemora(
        &data_dir,
        &["bind-scope", "Mnemora-Quipu@318b177d", "--project", ENGRAM_PROJECT],
    );
    assert!(
        !bad_scope.status.success(),
        "a non-canonical scope id is refused: {bad_scope:?}"
    );
    let stderr = String::from_utf8_lossy(&bad_scope.stderr);
    assert!(
        stderr.contains("Mnemora-Quipu@318b177d")
            && stderr.contains("<project>@<8 lowercase hex>"),
        "the S10 refusal names the value and the shape: {stderr}"
    );
    assert_eq!(
        binding_count(&data_dir.join("mnemora.db")),
        0,
        "the refusals wrote no binding"
    );

    // No install, no binding: like `backup`/`restore`, a wrong `--data-dir` is
    // refused instead of becoming a database this command invents.
    let missing_install = mnemora(
        &temp.path().join("not-an-install"),
        &["bind-scope", BIND_SCOPE, "--project", ENGRAM_PROJECT],
    );
    assert!(
        !missing_install.status.success(),
        "a wrong --data-dir is refused: {missing_install:?}"
    );
    assert!(
        String::from_utf8_lossy(&missing_install.stderr).contains("no mnemora database"),
        "the refusal names the missing database: {missing_install:?}"
    );
    assert!(
        !temp.path().join("not-an-install").join("mnemora.db").exists(),
        "the refusal created nothing"
    );

    // A real daemon owning that data directory: its pidfile names the process
    // holding the database, so the write is refused while it answers.
    let daemon = Daemon::spawn_at(&temp.path().join("runtime"));
    let refused = mnemora(
        &daemon.data_dir,
        &["bind-scope", BIND_SCOPE, "--project", ENGRAM_PROJECT],
    );
    assert!(
        !refused.status.success(),
        "a running daemon refuses the write: {refused:?}"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("stop the daemon first"),
        "the refusal says what to do: {stderr}"
    );
    assert!(
        stderr.contains(&daemon.home.join("mnemora.pid").display().to_string()),
        "the refusal names the pidfile it followed: {stderr}"
    );
    assert_eq!(
        binding_count(&daemon.data_dir.join("mnemora.db")),
        0,
        "the refusal wrote no binding"
    );
}

/// S17 `mnemora bind-scope`: the happy path, the read half `--show`, and the
/// `--force` gate in front of an overwrite (D15: a human decides which scope
/// owns an Engram project).
#[test]
fn bind_scope_writes_the_binding_and_show_reflects_it() {
    let temp = tempfile::tempdir().expect("temp dir");
    let data_dir = temp.path().join("data");
    let db_path = data_dir.join("mnemora.db");
    Store::open(&db_path)
        .expect("open the install")
        .close()
        .expect("close the install");

    let bound = mnemora(&data_dir, &["bind-scope", BIND_SCOPE, "--project", ENGRAM_PROJECT]);
    assert!(bound.status.success(), "bind-scope: {bound:?}");
    let stdout = String::from_utf8_lossy(&bound.stdout);
    assert!(
        stdout.contains(BIND_SCOPE) && stdout.contains(ENGRAM_PROJECT),
        "the command reports the binding it wrote: {stdout}"
    );

    // The promotion reader the daemon uses resolves the project to that scope.
    let store = Store::open(&db_path).expect("open the install");
    let found = store
        .with_connection(|conn| find_binding(conn, "engram", ENGRAM_PROJECT))
        .expect("read the binding the pipeline reads");
    assert_eq!(found.as_deref(), Some(BIND_SCOPE));

    // `--show` is the read half: it prints the binding and writes nothing.
    let shown = mnemora(&data_dir, &["bind-scope", "--show", BIND_SCOPE]);
    assert!(shown.status.success(), "bind-scope --show: {shown:?}");
    let stdout = String::from_utf8_lossy(&shown.stdout);
    assert!(
        stdout.contains(BIND_SCOPE) && stdout.contains(ENGRAM_PROJECT),
        "--show reflects the binding: {stdout}"
    );
    let unbound = mnemora(&data_dir, &["bind-scope", "--show", BIND_SCOPE_OTHER]);
    assert!(unbound.status.success(), "bind-scope --show: {unbound:?}");
    assert!(
        String::from_utf8_lossy(&unbound.stdout).contains("no bindings"),
        "an unbound scope reports that it is unbound: {unbound:?}"
    );

    // Rebinding the project the promotion pipeline resolves needs `--force`: an
    // accidental second scope would silently move every promoted ref.
    let refused = mnemora(
        &data_dir,
        &["bind-scope", BIND_SCOPE_OTHER, "--project", ENGRAM_PROJECT],
    );
    assert!(
        !refused.status.success(),
        "an overwrite without --force is refused: {refused:?}"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("--force") && stderr.contains(BIND_SCOPE),
        "the refusal names the flag and the current binding: {stderr}"
    );
    assert_eq!(
        store
            .with_connection(|conn| find_binding(conn, "engram", ENGRAM_PROJECT))
            .expect("read the unchanged binding"),
        Some(BIND_SCOPE.to_owned()),
        "the refusal changed nothing"
    );

    let forced = mnemora(
        &data_dir,
        &[
            "bind-scope",
            BIND_SCOPE_OTHER,
            "--project",
            ENGRAM_PROJECT,
            "--force",
        ],
    );
    assert!(forced.status.success(), "bind-scope --force: {forced:?}");
    assert_eq!(
        store
            .with_connection(|conn| find_binding(conn, "engram", ENGRAM_PROJECT))
            .expect("read the rebound project"),
        Some(BIND_SCOPE_OTHER.to_owned()),
        "--force moved the project to the new scope"
    );
    let rebound_show = mnemora(&data_dir, &["bind-scope", "--show", BIND_SCOPE_OTHER]);
    let stdout = String::from_utf8_lossy(&rebound_show.stdout);
    assert!(
        stdout.contains(BIND_SCOPE_OTHER) && stdout.contains(ENGRAM_PROJECT),
        "--show reflects the rebound scope: {stdout}"
    );
    let superseded_show = mnemora(&data_dir, &["bind-scope", "--show", BIND_SCOPE]);
    let stdout = String::from_utf8_lossy(&superseded_show.stdout);
    assert!(
        stdout.contains("no bindings"),
        "the superseded scope is no longer bound: {stdout}"
    );
    store.close().expect("close the install");
}

/// Number of `mq_scope_bindings` rows in the database at `db_path`.
fn binding_count(db_path: &Path) -> i64 {
    let store = Store::open(db_path).expect("open the database");
    let count = store
        .read(|conn| conn.query_row("SELECT COUNT(*) FROM mq_scope_bindings", [], |row| row.get(0)))
        .expect("count bindings");
    store.close().expect("close the database");
    count
}

/// (19) The level knob is real: an unknown `MNEMORA_LOG_LEVEL` fails before any
/// state file is created instead of being silently ignored.
#[test]
fn invalid_log_level_environment_fails_fast() {
    let temp = tempfile::tempdir().expect("temp dir");
    let data_dir = temp.path().join("data");
    let output = std::process::Command::new(common::BIN)
        .envs([("MNEMORA_LOG_LEVEL", "chatty")])
        .arg("run")
        .arg("--port")
        .arg("0")
        .arg("--data-dir")
        .arg(&data_dir)
        .output()
        .expect("run mnemora with a bad log level");
    assert!(!output.status.success(), "a bad level is fatal: {output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("MNEMORA_LOG_LEVEL") && stderr.contains("error|warn|info|debug"),
        "diagnostic names the knob and the vocabulary: {stderr}"
    );
    assert!(
        !temp.path().join("mnemora.pid").exists(),
        "nothing was started or locked"
    );
}
