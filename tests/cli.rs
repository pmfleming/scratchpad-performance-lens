use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

/// Runs `bin` with a machine lock of its own, so that a test neither waits
/// for nor blocks the real one.
fn run(bin: &str, root: &Path, args: &[&str]) -> Output {
    run_locking_in(bin, root, args, &lock_directory())
}

/// [`run`] with the machine lock in `directory`.
fn run_locking_in(bin: &str, root: &Path, args: &[&str], directory: &Path) -> Output {
    Command::new(bin)
        .args(args)
        .current_dir(root)
        .env("XDG_RUNTIME_DIR", directory)
        // A run store of its own: a test never touches the default one.
        .env("XDG_STATE_HOME", directory.join("state"))
        .env("SPLENS_QUIET_CHECK", "off")
        .env_remove("SPLENS_MACHINE_LOCK")
        .output()
        .expect("lens should run")
}

fn payload(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn both_entrypoints_expose_catalog_and_telemetry_contracts() {
    let root = tempfile::tempdir().unwrap();
    for bin in [
        env!("CARGO_BIN_EXE_splens"),
        env!("CARGO_BIN_EXE_scratchpad-performance-lens"),
    ] {
        let catalog = payload(&run(bin, root.path(), &["catalog"]));
        let ids: Vec<_> = catalog["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|task| task["id"].as_str())
            .collect();
        for id in [
            "performance.search",
            "performance.performance-review",
            "telemetry.app-package",
        ] {
            assert!(ids.contains(&id));
        }
        let telemetry = payload(&run(bin, root.path(), &["telemetry"]));
        assert!(telemetry.get("manifest").is_some());
    }
}

#[test]
fn project_code_metrics_uses_a_self_contained_git_history() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    // Artifacts land in target/analysis, which must not count as project sources.
    std::fs::write(root.path().join(".gitignore"), "target/\n")?;
    std::fs::create_dir(root.path().join("src"))?;
    std::fs::write(root.path().join("src/main.rs"), "fn main() {}\n")?;
    for args in [
        vec!["init"],
        vec!["add", "."],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "fixture",
        ],
    ] {
        let output = Command::new("git")
            .args(args)
            .current_dir(root.path())
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let output = run(
        env!("CARGO_BIN_EXE_splens"),
        root.path(),
        &["measure", "project-code"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&std::fs::read(
        root.path()
            .join("target/analysis/project_code_metrics.json"),
    )?)?;
    assert_eq!(report["current"]["application"], 1);
    assert_eq!(report["history"].as_array().unwrap().len(), 1);
    Ok(())
}

#[test]
fn schema_export_writes_typed_artifact_contracts() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let output = run(
        env!("CARGO_BIN_EXE_splens"),
        root.path(),
        &["schema", "export"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let index: Value =
        serde_json::from_slice(&std::fs::read(root.path().join("schemas/index.json"))?)?;
    for (id, required) in [
        (
            "performance_review",
            vec!["promise_health", "failed_before_promise"],
        ),
        (
            "capacity_report",
            vec!["first_failure_workload", "workload_value"],
        ),
        (
            "measure_run",
            vec![
                "phase_totals",
                "exclusive_seconds",
                "unattributed_seconds",
                "fresh",
            ],
        ),
        (
            "residency_trial",
            vec!["metric_ns", "result_digest", "memory_profile_bytes"],
        ),
        (
            "residency_ladder",
            vec!["diagnostic_only", "promise_eligible", "gaps"],
        ),
        (
            "outcome",
            vec!["durability_at_endpoint", "store_uncontrolled", "endpoint"],
        ),
        (
            "frame_cases",
            vec!["listed_cases", "markdown_work_zero", "windows_honoured"],
        ),
        (
            "ab_comparison",
            vec![
                "base_first_ratio",
                "candidate_first_ratio",
                "orders_disagree",
                "carried",
                "spans_boot",
            ],
        ),
    ] {
        assert!(index["schemas"]
            .as_array()
            .unwrap()
            .iter()
            .any(|schema| schema["id"] == id));
        let schema =
            std::fs::read_to_string(root.path().join(format!("schemas/{id}.schema.json")))?;
        for field in required {
            assert!(schema.contains(field));
        }
    }
    Ok(())
}

#[test]
fn all_rejects_unsatisfiable_registry_before_running_and_rejects_inapplicable_flags() {
    let root = tempfile::tempdir().unwrap();
    let profiles = root.path().join("target/analysis/flamegraphs");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(profiles.join("tab_operations_profile.svg"), "<svg/>").unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_splens"),
        root.path(),
        &[
            "measure",
            "all-with-flamegraphs",
            "--skip-bench",
            "--index-only",
        ],
    );
    assert!(!output.status.success());
    let analysis = root.path().join("target/analysis");
    assert!(!analysis.join("performance_review.json").exists());
    let execution: Value =
        serde_json::from_slice(&std::fs::read(analysis.join("measure_run.json")).unwrap()).unwrap();
    assert_eq!(execution["status"], "failed");
    assert!(execution["error"]
        .as_str()
        .unwrap()
        .contains("missing project measurement manifest"));
    assert!(execution["producers"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["status"] == "pending"));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("missing project measurement manifest")
    );
    for (tool, flag) in [
        ("capacity", "--fail-on-slow"),
        ("search", "--index-only"),
        ("unknown", "--skip-bench"),
    ] {
        let output = run(
            env!("CARGO_BIN_EXE_splens"),
            root.path(),
            &["measure", tool, flag],
        );
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("only applies") || stderr.contains("invalid value"),
            "{stderr}"
        );
    }
}

fn lock_directory() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("splens-tests-{}", std::process::id()))
}

#[test]
fn lock_runs_a_command_under_the_machine_lock_without_taking_it_twice() {
    let root = tempfile::tempdir().unwrap();
    let bin = env!("CARGO_BIN_EXE_splens");
    let held = |args: &[&str]| {
        let output = run(bin, root.path(), args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    let print = ["sh", "-c", "echo $SPLENS_MACHINE_LOCK"];
    let shared = [&["lock", "--shared", "--"][..], &print].concat();
    assert_eq!(held(&shared), "shared");
    // Nested under an exclusive lock: no second lock, so no wait on itself.
    let nested = [&["lock", "--", bin, "lock", "--shared", "--"][..], &print].concat();
    assert_eq!(held(&nested), "exclusive");
    let status = run(bin, root.path(), &["lock", "--", "sh", "-c", "exit 7"]);
    assert_eq!(status.status.code(), Some(7));
    // Under a shared lock an exclusive one can never be had: refuse, never hang.
    let refused = run(
        bin,
        root.path(),
        &["lock", "--shared", "--", bin, "lock", "--", "true"],
    );
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("shared"));
}

#[test]
fn a_busy_lock_is_waited_for_within_a_bound_that_names_the_holder() {
    let root = tempfile::tempdir().unwrap();
    // A lock file of its own: this process holds it, and every other test
    // in this binary would see its own ancestor holding the lock.
    let directory = lock_directory().join("busy");
    let path = directory.join("splens/machine.lock");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .unwrap();
    file.lock_shared().unwrap();
    let bin = env!("CARGO_BIN_EXE_splens");
    // Shared holders share; an exclusive request waits, then names the holder.
    assert!(run_locking_in(
        bin,
        root.path(),
        &["lock", "--shared", "--", "true"],
        &directory
    )
    .status
    .success());
    let output = run_locking_in(
        bin,
        root.path(),
        &["lock", "--wait-secs", "1", "--", "true"],
        &directory,
    );
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("pid {}", std::process::id())),
        "{stderr}"
    );
    file.unlock().unwrap();
}

#[test]
fn measure_under_a_shared_lock_refuses_to_time_and_records_why() {
    let root = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_splens"))
        .args(["measure", "slowspots"])
        .current_dir(root.path())
        .env("XDG_RUNTIME_DIR", lock_directory())
        .env("XDG_STATE_HOME", lock_directory().join("state"))
        .env("SPLENS_MACHINE_LOCK", "shared")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("shared machine lock"), "{stderr}");
    let run: Value = serde_json::from_slice(
        &std::fs::read(root.path().join("target/analysis/measure_run.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(run["status"], "failed");
    assert_eq!(run["machine_lock"]["inherited"], "shared");
    assert_eq!(run["producers"][0]["status"], "pending");
}

#[test]
fn db_commands_create_describe_check_and_list_a_store_of_their_own() {
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("state/perf.db");
    let database = database.to_str().unwrap();
    let bin = env!("CARGO_BIN_EXE_splens");
    let missing = run(bin, root.path(), &["db", "info", "--database", database]);
    assert!(!missing.status.success(), "info never creates a store");
    assert!(!std::path::Path::new(database).exists());
    let text = |args: &[&str]| {
        let output = run(bin, root.path(), args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    assert_eq!(
        text(&["db", "path", "--database", database]).trim(),
        database
    );
    assert!(text(&["db", "init", "--database", database]).contains("at schema step 6"));
    assert!(text(&["db", "info", "--database", database]).contains("schema step 1:"));
    assert!(text(&["db", "check", "--database", database]).contains("is intact"));
    assert!(text(&["db", "runs", "--database", database]).starts_with("run_id\t"));
    // A config file's `database` names the store too, relative to the project.
    std::fs::write(
        root.path().join("splens.toml"),
        "project_root = \".\"\ndatabase = \"state/perf.db\"\n",
    )
    .unwrap();
    assert_eq!(
        text(&["db", "path", "--config", "splens.toml"]).trim(),
        std::fs::canonicalize(database).unwrap().to_str().unwrap()
    );
}

#[test]
fn a_store_that_cannot_be_opened_keeps_the_json_and_fails_the_run() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join(".gitignore"), "target/\n")?;
    std::fs::write(root.path().join("blocker"), "a file, not a directory")?;
    for args in [
        vec!["init", "-q"],
        vec!["add", "."],
        vec![
            "-c",
            "user.name=F",
            "-c",
            "user.email=f@example.invalid",
            "commit",
            "-q",
            "-m",
            "f",
        ],
    ] {
        let status = Command::new("git")
            .args(args)
            .current_dir(root.path())
            .status()?;
        assert!(status.success());
    }
    let output = run(
        env!("CARGO_BIN_EXE_splens"),
        root.path(),
        &["measure", "project-code", "--database", "blocker/perf.db"],
    );
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("the run store"), "{stderr}");
    assert!(stderr.contains("every verdict stands"), "{stderr}");
    let analysis = root.path().join("target/analysis");
    assert!(analysis.join("project_code_metrics.json").is_file());
    let record: Value = serde_json::from_slice(&std::fs::read(analysis.join("measure_run.json"))?)?;
    assert_eq!(
        record["status"], "completed",
        "the run's own verdict is unchanged"
    );
    assert_eq!(record["store"]["status"], "failed");
    assert!(record["store"]["error"].as_str().is_some());
    Ok(())
}

#[test]
fn a_selection_mistake_exits_2_before_anything_runs() {
    let root = tempfile::tempdir().unwrap();
    let bin = env!("CARGO_BIN_EXE_splens");
    for args in [
        vec!["measure", "promises", "--promise", "many_tabs"],
        vec!["plan", "promises", "--promise", "many_tabs"],
        vec!["measure", "promises", "--scenario", "x"],
        vec!["measure", "promises", "--full", "--promise", "many_tabs"],
    ] {
        let output = run(bin, root.path(), &args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(!root
            .path()
            .join("target/analysis/measure_run.json")
            .exists());
    }
}
