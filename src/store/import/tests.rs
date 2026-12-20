//! Importing a mixed result directory: what binds, what stays a fragment,
//! and that everything comes back out byte for byte.
use super::{import, Outcome, Request};
use crate::store::{check, export, Store};
use anyhow::Result;
use serde_json::json;
use std::path::{Path, PathBuf};

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()?;
    anyhow::ensure!(output.status.success(), "git {args:?}");
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// A project whose manifest at its one commit defines two resource cases.
fn project() -> Result<(tempfile::TempDir, String)> {
    let root = tempfile::tempdir()?;
    std::fs::create_dir(root.path().join("benches"))?;
    let manifest = json!({"version": 1, "resource_budgets": {
        "s1": {"metric": "/elapsed_ns", "max": 10, "unit": "ns"},
        "s2": {"metric": "/elapsed_ns", "max": 10, "unit": "ns"}}});
    std::fs::write(
        root.path().join("benches/measurement_manifest.json"),
        manifest.to_string(),
    )?;
    git(root.path(), &["init", "-q"])?;
    git(root.path(), &["add", "."])?;
    git(root.path(), &["commit", "-q", "-m", "manifest"])?;
    let revision = git(root.path(), &["rev-parse", "HEAD"])?;
    Ok((root, revision))
}

fn sidecar(bytes: &[u8], pid: i64, started: f64, revision: &str) -> Vec<u8> {
    json!({"version": 1, "run_id": format!("{pid}-{started:.9}"), "started_at": started,
        "finished_at": started + 1.0, "status": "valid",
        "artifact_fingerprint": crate::provenance::fingerprint(bytes),
        "context": {"revision": revision, "source_fingerprint": "f00d", "dirty_state": "",
                    "measurement_environment": {"cpu": "test"}, "host": "test-host"},
        "conditions": {"before": {"load": 0.1}, "after": {"load": 0.2}},
        "measurement_quality": {"status": "stable"}})
    .to_string()
    .into_bytes()
}

/// A directory like `target/analysis` after a focused rerun: its run record
/// and resource artifact are one invocation (pid 4242), its capacity
/// artifact an older one, plus another tool's database.
fn analysis(directory: &Path, revision: &str) -> Result<()> {
    let record = json!({"schema_version": 1, "selection": "resources", "started_at": 1000.0,
        "status": "completed", "measurement_scope": "lens", "promise_evidence": false,
        "elapsed_seconds": 10.0, "producers": [{"tool": "resources", "artifact": "resource_profiles.json",
        "status": "completed", "started_at": 1000.1, "elapsed_seconds": 9.0, "error": null,
        "requested_scenarios": ["s1"]}]});
    let resources = json!({"meta": {}, "scenarios": [{"scenario": "s1", "budget_status": "pass",
        "samples": [{"step_index": 0, "launch_index": 0, "elapsed_ns": 5, "status": "ok"}]}]})
    .to_string();
    let capacity = json!({"meta": {}, "scenarios": []}).to_string();
    let files: [(&str, Vec<u8>); 6] = [
        ("measure_run.json", record.to_string().into_bytes()),
        ("resource_profiles.json", resources.clone().into_bytes()),
        (
            "resource_profiles.json.provenance.json",
            sidecar(resources.as_bytes(), 4242, 1000.2, revision),
        ),
        ("capacity_report.json", capacity.clone().into_bytes()),
        (
            "capacity_report.json.provenance.json",
            sidecar(capacity.as_bytes(), 77, 500.0, revision),
        ),
        ("lens.db", b"SQLite format 3\0rest".to_vec()),
    ];
    for (name, bytes) in files {
        std::fs::write(directory.join(name), bytes)?;
    }
    std::fs::create_dir(directory.join("notes"))?;
    std::fs::write(directory.join("notes/compare.txt"), "by hand\n")?;
    Ok(())
}

fn probe_logs(directory: &Path) -> Result<()> {
    for (name, text) in [
        (
            "resource_probe-4242-1000500000000.ndjson",
            "{\"event\":\"step_started\",\"scenario\":\"s1\"}\n{\"elapsed_ns\":5}\n",
        ),
        ("resource_probe-4242-1000500000000.stderr", ""),
        ("resource_probe-4242-5000000000000.ndjson", "late\n"),
        (
            "resource_probe-99-1000500000000.ndjson",
            "another process\n",
        ),
    ] {
        std::fs::write(directory.join(name), text)?;
    }
    Ok(())
}

struct Fixture {
    _directories: Vec<tempfile::TempDir>,
    store: Store,
    root: PathBuf,
    results: PathBuf,
    logs: PathBuf,
    revision: String,
}

fn fixture() -> Result<Fixture> {
    let (root, revision) = project()?;
    let results = tempfile::tempdir()?;
    let logs = tempfile::tempdir()?;
    let state = tempfile::tempdir()?;
    analysis(results.path(), &revision)?;
    probe_logs(logs.path())?;
    Ok(Fixture {
        store: Store::open(&state.path().join("perf.db"))?,
        root: root.path().to_owned(),
        results: results.path().to_owned(),
        logs: logs.path().to_owned(),
        revision,
        _directories: vec![root, results, logs, state],
    })
}

fn request<'a>(
    fixture: &Fixture,
    producers: &'a [crate::store::selection::Producer],
) -> Request<'a> {
    Request {
        directory: fixture.results.clone(),
        purpose: "history",
        revision: Some(fixture.revision.clone()),
        note: None,
        project_root: fixture.root.clone(),
        project_name: "fixture".into(),
        probe_logs: Some(fixture.logs.clone()),
        probe_pid: None,
        producers,
        command: vec!["splens".into(), "db".into(), "import".into()],
    }
}

fn texts(store: &Store, sql: &str) -> Vec<String> {
    store
        .rows(sql, Vec::new())
        .unwrap()
        .into_iter()
        .map(|row| row.iter().map(check::display).collect::<Vec<_>>().join("|"))
        .collect()
}

#[test]
fn a_mixed_directory_binds_one_invocation_and_keeps_the_rest_as_fragments() -> Result<()> {
    let fixture = fixture()?;
    let producers = crate::cli::store_producers();
    let Outcome::Imported {
        run_id,
        import_id,
        account,
    } = import(&fixture.store, &request(&fixture, &producers))?
    else {
        panic!("a first import imports");
    };
    let run_id = run_id.expect("the run record makes a run");
    assert_eq!(account["pid"], 4242);
    let store = &fixture.store;
    assert_eq!(
        texts(store, "SELECT provenance, status, purpose FROM run"),
        ["verified_by_import|completed|history"]
    );
    assert_eq!(
        texts(
            store,
            "SELECT case_id, disposition, reason, state FROM run_item ORDER BY case_id"
        ),
        [
            "resource_budgets/s1|selected|measured by resources|reported",
            "resource_budgets/s2|not_selected|not among --scenario|not_run"
        ]
    );
    assert_eq!(
        texts(
            store,
            "SELECT case_id, inventory_case, budget_status, sample_count FROM case_result"
        ),
        ["s1|resource_budgets/s1|pass|1"]
    );
    let files = texts(
        store,
        "SELECT path, disposition FROM import_file ORDER BY path",
    );
    assert_eq!(
        files,
        [
            "capacity_report.json|fragment",
            "capacity_report.json.provenance.json|fragment",
            "lens.db|skipped",
            "measure_run.json|run_file",
            "notes/compare.txt|run_file",
            "probe-logs/resource_probe-4242-1000500000000.ndjson|launch_output",
            "probe-logs/resource_probe-4242-1000500000000.stderr|launch_output",
            "probe-logs/resource_probe-4242-5000000000000.ndjson|fragment",
            "resource_profiles.json|run_file",
            "resource_profiles.json.provenance.json|run_file",
        ]
    );
    let capacity = texts(
        store,
        "SELECT reason FROM import_file WHERE path = 'capacity_report.json'",
    );
    assert!(capacity[0].contains("invocation 77-"), "{capacity:?}");
    assert_eq!(texts(store, "SELECT COUNT(*) FROM event"), ["2"]);
    assert_eq!(
        texts(store, "SELECT revision, source_fingerprint FROM source"),
        [format!("{}|f00d", fixture.revision)]
    );
    assert!(check::check(store)?.is_empty());

    // Everything comes back out byte for byte.
    let out = tempfile::tempdir()?;
    export::run(store, &run_id, out.path())?;
    for name in [
        "measure_run.json",
        "resource_profiles.json",
        "resource_profiles.json.provenance.json",
        "notes/compare.txt",
    ] {
        assert_eq!(
            std::fs::read(out.path().join(name))?,
            std::fs::read(fixture.results.join(name))?,
            "{name}"
        );
    }
    assert_eq!(
        std::fs::read(
            out.path()
                .join("launches/resource_probe-4242-1000500000000.ndjson")
        )?,
        std::fs::read(
            fixture
                .logs
                .join("resource_probe-4242-1000500000000.ndjson")
        )?
    );
    let all = tempfile::tempdir()?;
    let written = export::import(store, &import_id, all.path())?;
    assert_eq!(written.len(), 9, "every file but the skipped database");
    assert_eq!(
        std::fs::read(all.path().join("capacity_report.json"))?,
        std::fs::read(fixture.results.join("capacity_report.json"))?
    );
    assert_eq!(
        std::fs::read(
            all.path()
                .join("probe-logs/resource_probe-4242-5000000000000.ndjson")
        )?,
        b"late\n"
    );

    // The same content again adds nothing.
    let again = import(store, &request(&fixture, &producers))?;
    assert!(
        matches!(again, Outcome::AlreadyImported { ref runs, .. } if runs == std::slice::from_ref(&run_id))
    );
    assert_eq!(texts(store, "SELECT COUNT(*) FROM run"), ["1"]);
    Ok(())
}

#[test]
fn a_revision_that_contradicts_the_sidecars_is_refused() -> Result<()> {
    let fixture = fixture()?;
    let producers = crate::cli::store_producers();
    let mut wrong = request(&fixture, &producers);
    wrong.revision = Some("0123456789abcdef".into());
    let refused = import(&fixture.store, &wrong).unwrap_err().to_string();
    assert!(refused.contains("contradicts"), "{refused}");
    assert_eq!(
        texts(&fixture.store, "SELECT COUNT(*) FROM import_batch"),
        ["0"]
    );
    Ok(())
}

#[test]
fn without_sidecars_a_run_is_asserted_and_without_a_record_nothing_binds() -> Result<()> {
    let fixture = fixture()?;
    for name in [
        "resource_profiles.json.provenance.json",
        "capacity_report.json.provenance.json",
    ] {
        std::fs::remove_file(fixture.results.join(name))?;
    }
    let producers = crate::cli::store_producers();
    let mut asserted = request(&fixture, &producers);
    asserted.probe_pid = Some(4242);
    import(&fixture.store, &asserted)?;
    assert_eq!(
        texts(&fixture.store, "SELECT provenance FROM run"),
        ["asserted_by_import"]
    );
    assert_eq!(texts(&fixture.store, "SELECT COUNT(*) FROM launch"), ["1"]);
    std::fs::remove_file(fixture.results.join("measure_run.json"))?;
    let Outcome::Imported { run_id, .. } = import(&fixture.store, &request(&fixture, &producers))?
    else {
        panic!("new content imports");
    };
    assert_eq!(run_id, None);
    let unbound = texts(&fixture.store, "SELECT DISTINCT disposition FROM import_file f JOIN import_batch b ON b.import_id = f.import_id WHERE f.run_id IS NULL AND f.disposition <> 'skipped'");
    assert_eq!(unbound, ["fragment"]);
    Ok(())
}
