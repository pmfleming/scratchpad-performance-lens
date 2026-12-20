use serde_json::{json, Value};
use std::process::Command;

/// `splens` with a machine lock of its own, so that a test neither waits for
/// nor blocks the real one.
fn splens() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_splens"));
    command
        .env("XDG_RUNTIME_DIR", lock_directory())
        // A run store of its own: a test never touches the default one.
        .env("XDG_STATE_HOME", lock_directory().join("state"))
        // These runs time stand-in probes on a machine that is building and
        // testing: the quiet-machine check would wait for it.
        .env("SPLENS_QUIET_CHECK", "off")
        .env_remove("SPLENS_MACHINE_LOCK");
    command
}

fn lock_directory() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("splens-tests-{}", std::process::id()))
}

/// The run built its probes in one Cargo call before the producer and
/// recorded the launched executable's SHA-256 and length.
fn assert_built_once_and_identified(
    root: &std::path::Path,
    destination: &std::path::Path,
) -> anyhow::Result<()> {
    let payload: Value = serde_json::from_slice(&std::fs::read(
        root.join("target/analysis/frame_metrics.json"),
    )?)?;
    assert!(
        std::path::Path::new(payload["meta"]["probe_executable"].as_str().unwrap())
            .starts_with(destination)
    );
    let run: Value = serde_json::from_slice(&std::fs::read(
        root.join("target/analysis/measure_run.json"),
    )?)?;
    let builds: Vec<_> = run["phases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|span| span["kind"] == "build")
        .collect();
    // The batch names a probe the fixture lacks, so each probe is retried alone.
    assert!(builds[0]["label"]
        .as_str()
        .unwrap()
        .contains("--bin frame_metrics --bin realistic_frame_metrics"));
    assert_eq!(builds[0]["outcome"], "failed");
    assert!(builds.iter().any(|span| span["outcome"] == "ok"
        && span["cargo_targets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|target| target["name"] == "frame_metrics" && target["fresh"].is_boolean())));
    let producer_builds = run["producers"][0]["phases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|span| span["kind"] == "build")
        .count();
    assert_eq!(producer_builds, 0, "the producer must not call Cargo again");
    let executables = run["executables"].as_array().unwrap();
    assert_eq!(executables.len(), 1);
    let probe = &executables[0];
    assert_eq!(probe["target"], "frame_metrics");
    assert_eq!(probe["role"], "probe");
    assert_eq!(probe["sha256"].as_str().unwrap().len(), 64);
    let path = std::path::Path::new(probe["path"].as_str().unwrap());
    assert!(path.starts_with(destination));
    assert_eq!(probe["length_bytes"], std::fs::metadata(path)?.len());
    Ok(())
}

/// A crate at `root` with one frame probe, a stale `target/release` binary
/// that must never run, and the relocated target directory it returns.
fn frame_probe_crate(root: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    std::fs::create_dir_all(root.join("src/bin"))?;
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='fixture'\nversion='0.1.0'\nedition='2021'\n",
    )?;
    let report = json!({"meta":{},"scenarios":[{"scenario_id":"test", "frame_count":10,
        "p95_ms":1,"p99_ms":2,"budget_ms":8,"p99_budget_ms":12}]})
    .to_string();
    std::fs::write(
        root.join("src/bin/frame_metrics.rs"),
        format!("fn main() {{ print!(\"{{}}\", {report:?}); }}"),
    )?;
    std::fs::create_dir_all(root.join("target/release"))?;
    std::fs::write(
        root.join("target/release/frame_metrics"),
        "must never execute stale binary",
    )?;
    Ok(root.join("relocated-build"))
}

#[test]
fn probes_use_cargo_executables_with_environment_or_configured_target_directories(
) -> anyhow::Result<()> {
    for via_environment in [true, false] {
        let root = tempfile::tempdir()?;
        let destination = frame_probe_crate(root.path())?;
        let mut command = splens();
        command
            .args(["measure", "frame-metrics"])
            .current_dir(root.path())
            .env_remove("CARGO_TARGET_DIR");
        if via_environment {
            command.env("CARGO_TARGET_DIR", &destination);
        } else {
            std::fs::create_dir(root.path().join(".cargo"))?;
            std::fs::write(
                root.path().join(".cargo/config.toml"),
                "[build]\ntarget-dir='relocated-build'\n",
            )?;
        }
        let output = command.output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_built_once_and_identified(root.path(), &destination)?;
        if via_environment {
            exercise_event_probes(root.path(), &destination)?;
            assert_probe_runs_stored(root.path())?;
            partial_runs_leave_the_root_files_alone(root.path(), &destination)?;
        }
    }
    Ok(())
}

fn exercise_event_probes(root: &std::path::Path, target: &std::path::Path) -> anyhow::Result<()> {
    use std::fs;
    let event = |scenario: &str, workload: u64, status: &str| {
        json!({"scenario":scenario,"step_index":0,
        "workload_value":workload,"elapsed_ns":95_000_000,"status":status,"measurement_scope":"prepared_operation",
            "live_growth_bytes":-100,"retained_live_bytes_before_teardown":350,"process_resources":{"read_bytes":1024},
            "phase_elapsed_ns":{"retained_cache_bytes":4194304,"cache_limit_bytes":4194304}})
    };
    let mut partial = event("partial", 1, "ok");
    partial["elapsed_ns"] = json!(10);
    let active = |scenario| json!({"event":"step_started","scenario":scenario,"step_index":1,"workload_value":2});
    let mut arms = Vec::new();
    for (id, text, ending) in [
        ("near", event("near", 1, "ok").to_string(), ""),
        (
            "partial",
            format!("{partial}\n{{}}\n{}\n{{truncated", active("partial")),
            "std::process::exit(7);",
        ),
        (
            "timeout",
            active("timeout").to_string(),
            "std::thread::sleep(std::time::Duration::from_secs(60));",
        ),
        ("later", partial.to_string().replace("partial", "later"), ""),
    ] {
        arms.push(format!("{id:?} => {{println!(\"{{}}\",{text:?});std::io::Write::flush(&mut std::io::stdout()).unwrap();{ending}}}"));
    }
    let stub = |arms: Vec<String>| {
        format!("fn main() {{for id in std::env::args().skip(2).step_by(2) {{match id.as_str() {{{}, _ => panic!(\"unknown scenario\")}}}}}}",arms.join(","))
    };
    arms.push("\"omitted\" => {}".into());
    fs::write(root.join("src/bin/resource_probe.rs"), stub(arms))?;
    let definitions = [
        ("large_file_first_visible_ceiling", 1_073_741_824, "bytes"),
        (
            "large_file_background_index_ceiling",
            1_073_741_824,
            "bytes",
        ),
        ("in_memory_text_ingest_ceiling", 1_073_741_824, "bytes"),
        ("text_layout_ceiling", 134_217_728, "bytes"),
        ("many_file_first_visible_ceiling", 50_000, "files"),
        ("many_file_background_hydration_ceiling", 50_000, "files"),
        ("search_file_size_ceiling", 1_073_741_824, "bytes"),
        ("search_target_count_ceiling", 10_000, "files"),
        ("tab_count_ceiling", 10_000, "tabs"),
        ("split_count_ceiling", 1_000, "splits"),
        ("view_count_ceiling", 1_000, "views"),
        ("paste_size_ceiling", 134_217_728, "bytes"),
    ];
    let mut manifest = json!({"probes":{"resource_probe":["near","partial","timeout","later","omitted"]},"resource_budgets":{},"capacity_budgets":{}});
    for id in ["near", "partial", "timeout", "later"] {
        manifest["resource_budgets"][id] = json!({"metric":"/elapsed_ns","max":100_000_000});
    }
    let arms = definitions
        .into_iter()
        .map(|(id, workload, unit)| {
            manifest["capacity_budgets"][id] = json!({"threshold_ms":100});
            let lines = (0..3)
                .map(|repeat| {
                    let mut row = event(id, workload, "ok");
                    row["repeat_index"] = json!(repeat);
                    row["workload_unit"] = json!(unit);
                    row["expected_repetition_count"] = json!(3);
                    if id == "search_file_size_ceiling" {
                        row["measurement_scope"] = json!("prepared_search_component_completion");
                        row["result_value"] = json!(1);
                        row["measurement_contract"] = json!({"fixture_kind":"non_repeating","fixture_revision":2,
                            "production_path":true,"text_backing":"store","code_path":"search_target_ranges/production_worker_policy",
                            "search_fixture_revision":3,"document_bytes":workload,"expected_matches":1,"completion_endpoint":"all_ranges_returned"});
                    }
                    row.to_string()
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("{id:?} => println!(\"{{}}\",{lines:?})")
        })
        .collect();
    fs::write(root.join("src/bin/capacity_probe.rs"), stub(arms))?;
    fs::create_dir_all(root.join("benches"))?;
    fs::write(
        root.join("benches/measurement_manifest.json"),
        manifest.to_string(),
    )?;
    for (tool, success, file) in [
        ("resources", false, "resource_profiles.json"),
        ("capacity", true, "capacity_report.json"),
    ] {
        let output = splens()
            .args(["measure", tool])
            .current_dir(root)
            .env("CARGO_TARGET_DIR", target)
            .env("SPLENS_PROBE_TIMEOUT_SECS", "1")
            .output()?;
        assert_eq!(
            output.status.success(),
            success,
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value =
            serde_json::from_slice(&fs::read(root.join("target/analysis").join(file))?)?;
        let rows = report["scenarios"].as_array().unwrap();
        if success {
            assert_eq!(rows.len(), 12);
            assert!(rows
                .iter()
                .all(|row| row["samples"][0]["repetition_count"] == 9
                    && row["samples"][0]["complete"] == true));
            let search = rows
                .iter()
                .find(|row| row["scenario"] == "search_file_size_ceiling")
                .unwrap();
            assert_eq!(search["samples"][0]["result_value"], 1);
            assert_eq!(search["within_budget_workload"], 1_073_741_824);
        } else {
            assert_eq!(report["meta"]["probe_status"], "partial");
            assert_eq!(rows.len(), 4);
            assert_eq!(report["meta"]["missing_scenarios"], json!(["omitted"]));
            let near = rows.iter().find(|row| row["scenario"] == "near").unwrap();
            assert_eq!(near["samples"].as_array().unwrap().len(), 3);
            let sample = &near["samples"][0];
            assert_eq!(sample["retained_live_bytes_before_teardown"], 350);
            assert_eq!(sample["live_growth_bytes"], -100);
            assert_eq!(sample["process_resources"]["read_bytes"], 1024);
            assert_eq!(sample["cache_bound_held"], true);
            for id in ["partial", "timeout"] {
                assert!(
                    rows.iter().find(|row| row["scenario"] == id).unwrap()["samples"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|sample| sample["status"] == "error")
                );
            }
        }
    }
    manifest["probes"]["resource_probe"] = json!(["near", "later"]);
    manifest["probe_fixture_groups"] =
        json!({"resource_probe":[{"id":"shared","scenarios":["near","later"]}]});
    manifest["resource_budgets"]["later"]["min_independent_launches"] = json!(4);
    fs::write(
        root.join("benches/measurement_manifest.json"),
        manifest.to_string(),
    )?;
    let output = splens()
        .args(["measure", "resources"])
        .current_dir(root)
        .env("CARGO_TARGET_DIR", target)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&fs::read(
        root.join("target/analysis/resource_profiles.json"),
    )?)?;
    assert_eq!(report["meta"]["probe_status"], "completed");
    for row in report["scenarios"].as_array().unwrap() {
        let samples = row["samples"].as_array().unwrap();
        assert_eq!(samples.len(), 4);
        for (index, sample) in samples.iter().enumerate() {
            assert_eq!(sample["launch_index"], index);
            assert_eq!(sample["independent_launch_count"], 4);
            assert_eq!(sample["shared_fixture_group"], "shared");
            assert_eq!(sample["launch_scenarios"], json!(["near", "later"]));
            assert_eq!(
                sample["launch_measurement_quality"]["scope"],
                "independent_probe_launch_including_setup"
            );
        }
    }
    Ok(())
}

/// A focused or filtered run writes only its own directory; the full
/// capacity artifact at the root stays byte for byte.
fn partial_runs_leave_the_root_files_alone(
    root: &std::path::Path,
    target: &std::path::Path,
) -> anyhow::Result<()> {
    let output_dir = root.join("target/analysis");
    let full = std::fs::read(output_dir.join("capacity_report.json"))?;
    let measure = |args: &[&str]| {
        splens()
            .args(args)
            .current_dir(root)
            .env("CARGO_TARGET_DIR", target)
            .output()
    };
    for args in [
        vec!["measure", "capacity", "--scenario", "tab_count_ceiling"],
        vec!["measure", "capacity", "--case", "tab_count_ceiling"],
    ] {
        let output = measure(&args)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            stdout.lines().last(),
            Some("PARTIAL: 0 of 0 gates run"),
            "{stdout}"
        );
    }
    let refused = measure(&[
        "measure",
        "capacity",
        "--case",
        "tab_count_ceiling",
        "--require-full",
    ])?;
    assert_eq!(refused.status.code(), Some(4));
    assert_eq!(
        std::fs::read(output_dir.join("capacity_report.json"))?,
        full
    );
    let kinds = run_kinds(&output_dir)?;
    assert_eq!(kinds.iter().filter(|kind| *kind == "partial").count(), 2);
    assert!(kinds.iter().all(|kind| kind == "partial" || kind == "full"));
    Ok(())
}

/// The kind of every run directory under `output_dir`; each partial run's
/// capacity artifact holds only its one selected scenario.
fn run_kinds(output_dir: &std::path::Path) -> anyhow::Result<Vec<String>> {
    let mut kinds = Vec::new();
    for entry in std::fs::read_dir(output_dir.join("runs"))? {
        let directory = entry?.path();
        let run: Value =
            serde_json::from_slice(&std::fs::read(directory.join("measure_run.json"))?)?;
        let kind = run["run_scope"]["kind"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if kind == "partial" {
            let report: Value =
                serde_json::from_slice(&std::fs::read(directory.join("capacity_report.json"))?)?;
            assert_eq!(report["scenarios"].as_array().unwrap().len(), 1);
            assert_eq!(
                report["meta"]["requested_scenarios"],
                json!(["tab_count_ceiling"])
            );
        } else {
            assert!(directory.join("measure_run.json").is_file());
        }
        kinds.push(kind);
    }
    Ok(kinds)
}

#[test]
fn unverified_criterion_cannot_supply_evidence_or_pass_fail_on_slow() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let estimates = root
        .path()
        .join("target/criterion/search_active_file_size/16384/new");
    std::fs::create_dir_all(&estimates)?;
    std::fs::write(estimates.join("estimates.json"), "{truncated")?;
    std::fs::create_dir(root.path().join("benches"))?;
    std::fs::write(
        root.path().join("benches/search_benchmark_targets.json"),
        json!({
            "search_active_file_size": {"workload_family":"search", "threshold_ms":50}
        })
        .to_string(),
    )?;
    let output = splens()
        .args(["measure", "search", "--skip-bench", "--fail-on-slow"])
        .env_remove("CARGO_TARGET_DIR")
        .current_dir(root.path())
        .output()?;
    assert!(!output.status.success());
    let rows: Value = serde_json::from_slice(&std::fs::read(
        root.path().join("target/analysis/search_speed.json"),
    )?)?;
    assert_eq!(rows, json!([]));
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("no current verified Criterion run manifest"));
    let provenance: Value = serde_json::from_slice(&std::fs::read(
        root.path()
            .join("target/analysis/search_speed.json.provenance.json"),
    )?)?;
    assert_eq!(provenance["status"], "failed");
    Ok(())
}

/// The output lines of `splens db ARGS` on the test's run store.
fn db(root: &std::path::Path, args: &[&str]) -> anyhow::Result<Vec<String>> {
    let output = splens().arg("db").args(args).current_dir(root).output()?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?
        .lines()
        .map(str::to_owned)
        .collect())
}

/// Rows of a read-only query of the test's run store, tab-separated.
fn query(root: &std::path::Path, sql: &str) -> anyhow::Result<Vec<String>> {
    Ok(db(root, &["query", sql])?.into_iter().skip(1).collect())
}

/// Both probe runs of `exercise_event_probes` are in the run store; on
/// disk the capacity run's record replaced the resources run's.
fn assert_probe_runs_stored(root: &std::path::Path) -> anyhow::Result<()> {
    assert_stored(root, "resources", "resource_profiles.json")?;
    assert_stored(root, "capacity", "capacity_report.json")
}

/// The latest full `selection` run of the project at `root` (the one whose
/// files are at the root of the output directory) is in the run store:
/// the files it left export byte for byte, and every case of `file` has a
/// row with its sample count and budget verdict.
fn assert_stored(root: &std::path::Path, selection: &str, file: &str) -> anyhow::Result<()> {
    let analysis = root.join("target/analysis");
    let run_id = query(
        root,
        &format!("SELECT r.run_id FROM run r JOIN project p ON p.project_id = r.project_id WHERE r.selection = '{selection}' AND r.kind = 'full' AND p.first_seen_path = '{}' ORDER BY r.started_at DESC LIMIT 1", std::fs::canonicalize(root)?.display()),
    )?
    .pop()
    .expect("the run is stored");
    let out = tempfile::tempdir()?;
    let out_path = out.path().display().to_string();
    db(root, &["export", "--run", &run_id, "--out", &out_path])?;
    let record: Value =
        serde_json::from_slice(&std::fs::read(out.path().join("measure_run.json"))?)?;
    assert_eq!(record["store"]["status"], "written");
    for name in [file.to_owned(), format!("{file}.provenance.json")] {
        assert_eq!(
            std::fs::read(out.path().join(&name))?,
            std::fs::read(analysis.join(&name))?,
            "{name}"
        );
    }
    let stored = query(
        root,
        &format!("SELECT case_id, sample_count, budget_status FROM case_result WHERE run_id = '{run_id}' ORDER BY case_id"),
    )?;
    let report: Value = serde_json::from_slice(&std::fs::read(analysis.join(file))?)?;
    let mut expected: Vec<String> = report["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let samples: usize = row["samples"]
                .as_array()
                .unwrap()
                .iter()
                .map(|sample| {
                    sample["raw_repetitions"]
                        .as_array()
                        .map_or(1, |raw| raw.len().max(1))
                })
                .sum();
            let verdict = row["budget_status"].as_str().unwrap_or_default();
            format!("{}	{samples}	{verdict}", row["scenario"].as_str().unwrap())
        })
        .collect();
    expected.sort();
    assert_eq!(stored, expected, "{file}");
    Ok(())
}
