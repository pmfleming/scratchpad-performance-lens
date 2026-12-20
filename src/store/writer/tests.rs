//! The dual write, end to end through the writer: rows that agree with the
//! JSON a run wrote, crashes between and inside store writes, a second
//! writer, and a store that cannot be opened.
use super::{RunWriter, Start};
use crate::artifacts::measure_run::{
    MeasureRunArtifact, PhaseKind, PhaseSpan, ProducerRun, ProducerStatus, RunStatus, StoreStatus,
};
use crate::config::LensConfig;
use crate::store::selection::{Producer, Used};
use crate::store::{check, export, Store};
use anyhow::Result;
use serde_json::json;
use std::path::{Path, PathBuf};

const PRODUCERS: [(&str, &str, &str); 2] = [
    (
        "workflows",
        "search_workflow_metrics.json",
        "search_workflow_metrics",
    ),
    ("capacity", "capacity_report.json", "capacity_probe"),
];

/// A project with a manifest, and a run's output directory.
fn project() -> Result<(tempfile::TempDir, LensConfig)> {
    let root = crate::provenance::git_fixture()?;
    std::fs::create_dir(root.path().join("benches"))?;
    let manifest = json!({"version": 1,
        "probe_measurements": {"search_workflow_all_dispatch": {"probe": "search_workflow_metrics", "threshold_ms": 16}},
        "capacity_budgets": {"tab_count_ceiling": {"threshold_ms": 16}}});
    std::fs::write(
        root.path().join("benches/measurement_manifest.json"),
        manifest.to_string(),
    )?;
    let config = LensConfig::fixture(root.path());
    Ok((root, config))
}

fn used() -> Vec<Used> {
    PRODUCERS
        .iter()
        .map(|(tool, artifact, probe)| Used {
            producer: Producer {
                tool,
                artifact,
                benchmarks: &[],
                probes: std::slice::from_ref(probe),
                only: None,
            },
            skip_bench: false,
        })
        .collect()
}

fn start<'a>(config: &'a LensConfig, database: &Path, used: Vec<Used>) -> Start<'a> {
    Start {
        config,
        database: database.to_path_buf(),
        arguments: vec!["measure".into(), "test".into()],
        selection: "test",
        used,
        scenarios: &[],
        started_at: 1_800_000_000.5,
    }
}

/// Producer `index` writes its artifact, sidecar and one probe launch.
fn produce(config: &LensConfig, run: &mut MeasureRunArtifact, index: usize) -> Result<()> {
    let (tool, artifact, probe) = PRODUCERS[index];
    let body = if index == 0 {
        json!({"meta": {}, "scenarios": [{"name": "search_workflow_all_dispatch/10000",
            "measurement_status": "valid", "budget_status": "pass", "median_ms": 2.0,
            "sample_elapsed_ms": [1.0, 2.0, 3.0]}]})
    } else {
        json!({"meta": {}, "scenarios": [{"scenario": "tab_count_ceiling",
            "samples": [{"step_index": 0, "elapsed_ms": 4.0, "status": "ok"}]}]})
    };
    let bytes = body.to_string().into_bytes();
    std::fs::write(config.output_dir.join(artifact), &bytes)?;
    let sidecar = json!({"run_id": "1-1.0", "artifact_fingerprint": crate::provenance::fingerprint(&bytes),
        "conditions": {"before": {"load": 1}, "after": {"load": 2}}, "measurement_quality": {"status": "stable"}});
    std::fs::write(
        config
            .output_dir
            .join(format!("{artifact}.provenance.json")),
        sidecar.to_string(),
    )?;
    let output = config.output_dir.join(format!("{probe}-launch.ndjson"));
    std::fs::write(
        &output,
        "{\"event\":\"step_started\"}\n{\"elapsed_ns\":1}\n",
    )?;
    crate::launch_log::push(crate::launch_log::LaunchRecord {
        exit_code: Some(0),
        output: Some(output),
        ..crate::launch_log::launched(
            "probe",
            Path::new(probe),
            &["--scenario", "x"],
            (std::time::Instant::now(), 1.0),
        )
    });
    run.producers.push(ProducerRun {
        tool: tool.into(),
        artifact: artifact.into(),
        status: ProducerStatus::Completed,
        started_at: Some(1_800_000_001.0),
        elapsed_seconds: Some(1.0),
        phases: vec![PhaseSpan {
            kind: PhaseKind::ProbeLaunch,
            label: probe.into(),
            elapsed_seconds: 0.5,
            exclusive_seconds: 0.5,
            ..PhaseSpan::default()
        }],
        ..ProducerRun::default()
    });
    Ok(())
}

/// A whole fake run: both producers, then the run record.
fn fake_run(config: &LensConfig, database: &Path) -> Result<RunWriter> {
    crate::launch_log::with_log(|| {
        let mut writer = RunWriter::open(start(config, database, used()));
        let mut run = MeasureRunArtifact {
            schema_version: 2,
            selection: "test".into(),
            started_at: 1_800_000_000.5,
            ..MeasureRunArtifact::default()
        };
        for index in 0..PRODUCERS.len() {
            produce(config, &mut run, index)?;
            writer.producer(index, &run);
        }
        run.status = RunStatus::Completed;
        run.elapsed_seconds = Some(3.0);
        run.store = Some(writer.record(StoreStatus::Written));
        let bytes = serde_json::to_vec_pretty(&run)?;
        std::fs::write(config.output_dir.join("measure_run.json"), &bytes)?;
        writer.finish(&run, &bytes);
        Ok(writer)
    })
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
fn a_run_s_rows_agree_with_its_json_and_export_equals_what_it_wrote() -> Result<()> {
    let (_root, config) = project()?;
    let state = tempfile::tempdir()?;
    let database = state.path().join("perf.db");
    let writer = fake_run(&config, &database)?;
    assert_eq!(writer.failure(), None);
    let run_id = writer
        .record(StoreStatus::Written)
        .run_id
        .expect("a run id");
    let store = Store::open_existing(&database)?;
    assert_eq!(
        texts(&store, "SELECT status, purpose, provenance FROM run"),
        ["completed|measure|recorded"]
    );
    assert_eq!(
        texts(&store, "SELECT case_id, inventory_case, measurement_status, budget_status, sample_count FROM case_result ORDER BY case_id"),
        [
            "search_workflow_all_dispatch/10000|probe_measurements/search_workflow_all_dispatch|valid|pass|3",
            "tab_count_ceiling|capacity_budgets/tab_count_ceiling|||1",
        ]
    );
    assert_eq!(
        texts(
            &store,
            "SELECT case_id, state, producer FROM run_item ORDER BY case_id"
        ),
        [
            "capacity_budgets/tab_count_ceiling|reported|capacity",
            "probe_measurements/search_workflow_all_dispatch|reported|workflows"
        ]
    );
    assert_eq!(texts(&store, "SELECT COUNT(*) FROM launch"), ["2"]);
    assert_eq!(
        texts(&store, "SELECT arguments FROM launch WHERE ordinal = 0"),
        ["[\"--scenario\",\"x\"]"]
    );
    assert_eq!(
        texts(
            &store,
            "SELECT COUNT(*) FROM run_phase WHERE kind = 'probe_launch'"
        ),
        ["2"]
    );
    assert_eq!(texts(&store, "SELECT COUNT(*) FROM condition"), ["4"]);
    assert!(
        texts(&store, "SELECT source_id IS NOT NULL FROM run") == ["1"],
        "the run's source is bound"
    );
    assert!(check::check(&store)?.is_empty());
    let out = tempfile::tempdir()?;
    export::run(&store, &run_id, out.path())?;
    for name in [
        "measure_run.json",
        "search_workflow_metrics.json",
        "search_workflow_metrics.json.provenance.json",
        "capacity_report.json",
    ] {
        assert_eq!(
            std::fs::read(out.path().join(name))?,
            std::fs::read(config.output_dir.join(name))?,
            "{name}"
        );
    }
    assert_eq!(
        std::fs::read(
            out.path()
                .join("launches/search_workflow_metrics-launch.ndjson")
        )?,
        std::fs::read(
            config
                .output_dir
                .join("search_workflow_metrics-launch.ndjson")
        )?
    );
    Ok(())
}

#[test]
fn a_store_that_cannot_be_opened_fails_the_run_but_not_its_json() -> Result<()> {
    let (_root, config) = project()?;
    let state = tempfile::tempdir()?;
    std::fs::write(state.path().join("not-a-directory"), "")?;
    let database = state.path().join("not-a-directory/perf.db");
    let writer = fake_run(&config, &database)?;
    let record = writer.record(StoreStatus::Written);
    assert_eq!(record.status, StoreStatus::Failed);
    assert_eq!(record.run_id, None);
    assert!(record.error.is_some());
    assert!(writer.failure().is_some(), "the run will fail");
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(config.output_dir.join("measure_run.json"))?)?;
    assert_eq!(
        written["status"], "completed",
        "the verdict is the run's own"
    );
    assert_eq!(written["store"]["status"], "failed");
    Ok(())
}

/// Runs this test binary's `child` test with `variables` set.
fn spawn_child(variables: &[(&str, &str)]) -> std::process::Child {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "store::writer::tests::child",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .stdout(std::process::Stdio::piped());
    for (name, value) in variables {
        command.env(name, value);
    }
    command.spawn().unwrap()
}

/// The other process of the tests below: a fake run that may be stopped at
/// a fault point, or a writer that holds the store.
#[test]
fn child() {
    let Ok(directory) = std::env::var("SPLENS_TEST_STORE_CHILD") else {
        return;
    };
    let directory = PathBuf::from(directory);
    if std::env::var("SPLENS_TEST_STORE_HOLD").is_ok() {
        let store = Store::open(&directory.join("perf.db")).unwrap();
        futures_lite::future::block_on(store.connection.execute("BEGIN IMMEDIATE", ())).unwrap();
        store
            .execute("INSERT INTO blob VALUES('held', 0, X'')", Vec::new())
            .unwrap();
        println!("READY");
        std::thread::sleep(std::time::Duration::from_secs(30));
        return;
    }
    let config = LensConfig {
        project_name: "fixture".into(),
        project_root: directory.join("project"),
        output_dir: directory.join("project/target/analysis"),
        database: None,
    };
    fake_run(&config, &directory.join("perf.db")).unwrap();
}

fn crashed_run(fault: &str) -> Result<(tempfile::TempDir, tempfile::TempDir)> {
    let (root, config) = project()?;
    let state = tempfile::tempdir()?;
    std::os::unix::fs::symlink(root.path(), state.path().join("project"))?;
    let status = spawn_child(&[
        ("SPLENS_TEST_STORE_CHILD", state.path().to_str().unwrap()),
        ("SPLENS_TEST_STORE_FAULT", fault),
    ])
    .wait()?;
    assert_eq!(status.code(), Some(86), "the child stopped at {fault}");
    drop(config);
    Ok((root, state))
}

#[test]
fn a_crash_loses_at_most_the_producer_in_flight_and_the_run_is_abandoned() -> Result<()> {
    for (fault, written) in [("after:workflows", 1), ("inside:capacity", 1)] {
        let (_root, state) = crashed_run(fault)?;
        let database = state.path().join("perf.db");
        {
            let read = Store::open_existing(&database)?;
            assert_eq!(
                texts(&read, "SELECT status FROM run"),
                ["running"],
                "{fault}"
            );
        }
        let store = Store::open(&database)?;
        assert_eq!(
            texts(&store, "SELECT status FROM run"),
            ["abandoned"],
            "{fault}"
        );
        assert_eq!(
            texts(&store, "SELECT COUNT(*) FROM producer_run"),
            [written.to_string()],
            "{fault}"
        );
        assert_eq!(
            texts(&store, "SELECT tool FROM producer_run"),
            ["workflows"],
            "{fault}"
        );
        assert_eq!(
            texts(
                &store,
                "SELECT COUNT(*) FROM case_result WHERE artifact = 'capacity_report.json'"
            ),
            ["0"],
            "nothing half-written of {fault}"
        );
        assert_eq!(
            texts(&store, "SELECT COUNT(*) FROM launch"),
            ["1"],
            "{fault}"
        );
        assert!(check::check(&store)?.is_empty(), "{fault}");
    }
    Ok(())
}

#[test]
fn a_second_writer_waits_a_bounded_time_and_names_the_holder_while_readers_read() -> Result<()> {
    let state = tempfile::tempdir()?;
    let database = state.path().join("perf.db");
    Store::open(&database)?;
    let mut holder = spawn_child(&[
        ("SPLENS_TEST_STORE_CHILD", state.path().to_str().unwrap()),
        ("SPLENS_TEST_STORE_HOLD", "1"),
    ]);
    let stdout = holder.stdout.take().unwrap();
    let attempt = (|| -> Result<_> {
        let mut stdout = std::io::BufReader::new(stdout);
        let mut line = String::new();
        while !line.contains("READY") {
            line.clear();
            anyhow::ensure!(
                std::io::BufRead::read_line(&mut stdout, &mut line)? > 0,
                "holder ended"
            );
        }
        let mut store = Store::open_existing(&database)?;
        store.busy = std::time::Duration::from_millis(500);
        store.connection.busy_timeout(store.busy)?;
        let seen = texts(&store, "SELECT COUNT(*) FROM blob");
        let started = std::time::Instant::now();
        let refused = store.transaction(|_| Ok(())).unwrap_err().to_string();
        Ok((seen, refused, started.elapsed()))
    })();
    // Already ended is fine; it is reaped either way.
    let _ = holder.kill();
    holder.wait()?;
    let (seen, refused, waited) = attempt?;
    assert_eq!(seen, ["0"], "a reader sees committed rows only");
    assert!(
        waited >= std::time::Duration::from_millis(400)
            && waited < std::time::Duration::from_secs(5),
        "{waited:?}"
    );
    assert!(
        refused.contains(&format!("pid {}", holder.id())),
        "{refused}"
    );
    Ok(())
}
