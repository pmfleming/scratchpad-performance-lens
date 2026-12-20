//! `splens measure capacity --fast` end to end, in a child process with its
//! own machine lock, store and injected quiet readings, against a project
//! whose stand-in Cargo "builds" a stand-in capacity probe whose times a
//! test can scale per scenario.
use crate::frames::testing::{config, exit_code, expect, quiet, texts};
use crate::store::Store;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The capacity producer's scenarios, with their workload and unit.
const SCENARIOS: [(&str, u64, &str); 12] = [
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

struct Project {
    dir: tempfile::TempDir,
}

fn executable(path: &Path, script: &str) {
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// One finished repetition of `id`, with `ELAPSED` for the shell to fill.
fn event(id: &str, workload: u64, unit: &str, repeat: u64) -> String {
    let mut row = json!({"scenario": id, "step_index": 0, "workload_value": workload,
        "elapsed_ns": "ELAPSED", "status": "ok", "measurement_scope": "prepared_operation",
        "repeat_index": repeat, "workload_unit": unit, "expected_repetition_count": 3});
    if id == "search_file_size_ceiling" {
        row["measurement_scope"] = json!("prepared_search_component_completion");
        row["result_value"] = json!(1);
        let mut contract: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/search-capacity-contract.json"
        ))
        .unwrap();
        contract["document_bytes"] = json!(workload);
        row["measurement_contract"] = contract;
    }
    row.to_string().replace("\"ELAPSED\"", "ELAPSED")
}

impl Project {
    fn new() -> Self {
        let project = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        let root = project.path("project");
        std::fs::create_dir_all(root.join("benches")).unwrap();
        let git = Command::new("git")
            .arg("init")
            .arg("-q")
            .current_dir(&root)
            .status();
        assert!(git.unwrap().success());
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        let mut manifest = json!({"probes": {}, "resource_budgets": {}, "capacity_budgets": {}});
        let mut arms = String::new();
        for (id, workload, unit) in SCENARIOS {
            manifest["capacity_budgets"][id] = json!({"threshold_ms": 1000});
            let lines: Vec<String> = (0..3).map(|r| event(id, workload, unit, r)).collect();
            arms.push_str(&format!(
                "  {id}) for line in '{}'; do echo \"$line\" | sed \"s/ELAPSED/$e/\"; done;;\n",
                lines.join("' '")
            ));
        }
        std::fs::write(
            root.join("benches/measurement_manifest.json"),
            manifest.to_string(),
        )
        .unwrap();
        let factors = project.path("factors");
        std::fs::create_dir_all(&factors).unwrap();
        executable(
            &root.join("capacity_probe"),
            &format!(
                "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  [ \"$1\" = --scenario ] || {{ shift; continue; }}\n  id=$2; shift 2\n  f=$(cat '{}'/$id 2>/dev/null || echo 1)\n  e=$(awk -v f=\"$f\" 'BEGIN {{ printf \"%d\", 50000000 * f }}')\n  case $id in\n{arms}  esac\ndone\n",
                factors.display()
            ),
        );
        let bin = project.path("bin");
        std::fs::create_dir_all(&bin).unwrap();
        executable(
            &bin.join("cargo"),
            "#!/bin/sh\n[ \"$1\" = build ] || exit 1\nnext=\"\"\nfor arg in \"$@\"; do\n  if [ \"$next\" = bin ]; then\n    printf '{\"reason\":\"compiler-artifact\",\"target\":{\"name\":\"%s\",\"kind\":[\"bin\"]},\"executable\":\"%s/%s\",\"fresh\":true}\\n' \"$arg\" \"$PWD\" \"$arg\"\n  fi\n  next=\"\"\n  [ \"$arg\" = --bin ] && next=bin\ndone\nexit 0\n",
        );
        config(project.dir.path(), &root);
        std::fs::write(project.path("quiet.json"), json!([quiet()]).to_string()).unwrap();
        std::fs::write(project.path("control.json"), r#"[["stable", 1.01]]"#).unwrap();
        project
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Makes scenario `id` take `factor` times as long.
    fn slow(&self, id: &str, factor: f64) {
        std::fs::write(self.path("factors").join(id), factor.to_string()).unwrap();
    }

    /// Runs `splens ARGS --config lens.toml` in a child.
    fn run(&self, args: &[&str]) -> Output {
        let mut all: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        all.extend([
            "--config".into(),
            self.path("lens.toml").display().to_string(),
        ]);
        let path = format!(
            "{}:{}",
            self.path("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        // A fresh counter for each run's control readings.
        let _ = std::fs::remove_file(self.path("control.count"));
        let _ = std::fs::remove_file(self.path("quiet.count"));
        Command::new(std::env::current_exe().unwrap())
            .args([
                "cli::fast::tests::child",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("SPLENS_TEST_FAST_ARGS", json!(all).to_string())
            .env("PATH", path)
            .env("XDG_RUNTIME_DIR", self.path("runtime"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("SPLENS_TEST_CONDITIONS", self.path("quiet.json"))
            .env("SPLENS_TEST_FAST_CONTROL", self.path("control.json"))
            .env_remove("SPLENS_MACHINE_LOCK")
            .env_remove("SPLENS_MIN_INDEPENDENT_LAUNCHES")
            .output()
            .unwrap()
    }

    fn store(&self) -> Store {
        Store::open_existing(&self.path("perf.db")).unwrap()
    }

    /// The newest fast run's `fast-screen.json`.
    fn screen(&self) -> Value {
        let run = texts(
            &self.store(),
            "SELECT f.run_id FROM fast_run f JOIN run r ON r.run_id = f.run_id ORDER BY r.started_at DESC LIMIT 1",
        )[0]
        .clone();
        let path = self.path("out/runs").join(run).join("fast-screen.json");
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }
}

/// The other process of these tests.
#[test]
fn child() {
    let Ok(args) = std::env::var("SPLENS_TEST_FAST_ARGS") else {
        return;
    };
    let args: Vec<String> = serde_json::from_str(&args).unwrap();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = crate::cli::dispatch(&args);
    std::process::exit(result.map_or_else(|error| exit_code(&error), |()| 0));
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn row<'a>(screen: &'a Value, coordinate: &str) -> &'a Value {
    screen["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["coordinate"] == coordinate)
        .unwrap_or_else(|| panic!("no row {coordinate} in {screen:#}"))
}

#[test]
fn a_fast_screen_measures_once_repeats_the_unexpected_and_checks_what_stays() {
    let project = Project::new();
    // Nothing to compare with yet: every case is unreferenced and its first
    // clean observation becomes a provisional reference.
    let first = expect(
        project.run(&["measure", "capacity", "--fast"]),
        0,
        "first screen",
    );
    let text = stdout(&first);
    let headline = text
        .lines()
        .find(|line| line.contains("FAST SCREEN |"))
        .unwrap();
    assert!(headline.ends_with("FAST SCREEN | capacity | 12 selected | no promise evidence | automatic focused full check"), "{text}");
    let last = text.lines().last().unwrap();
    assert!(
        last.starts_with("FAST SCREEN | 12/12 attempted | 12 unreferenced"),
        "{last}"
    );
    assert!(last.contains("| exit 0 |"), "{last}");
    assert!(
        !project.path("out/capacity_report.json").exists(),
        "the root is never written"
    );
    let store = project.store();
    assert_eq!(texts(&store, "SELECT kind FROM run"), ["partial"]);
    assert_eq!(texts(&store, "SELECT COUNT(*) FROM gate_outcome"), ["0"]);
    let pinned = texts(
        &store,
        "SELECT COUNT(*) FROM fast_reference WHERE origin = 'fast' AND provisional = 1",
    );
    assert_eq!(pinned, ["24"], "a value and a status per scenario");
    // One scenario three times slower: repeated once, two agree, changed;
    // the full check confirms it; nothing else is repeated.
    project.slow("tab_count_ceiling", 3.0);
    let second = expect(
        project.run(&["measure", "capacity", "--fast"]),
        1,
        "a slower case",
    );
    let screen = project.screen();
    let changed = row(
        &screen,
        "capacity_budgets/tab_count_ceiling|10000|elapsed_ms",
    );
    assert_eq!(changed["word"], "changed", "{changed:#}");
    assert_eq!(changed["side"], "slower");
    assert_eq!(changed["observations"].as_array().unwrap().len(), 2);
    assert_eq!(
        changed["child"]["verdict"],
        "confirms",
        "{}",
        stdout(&second)
    );
    let passes = screen["passes"].as_array().unwrap();
    assert_eq!(passes.len(), 2);
    assert_eq!(
        passes[1]["scored_cases"],
        json!(["capacity_budgets/tab_count_ceiling"])
    );
    assert_eq!(screen["counts"]["expected"], 23);
    let child = screen["full_check"]["run_id"].as_str().unwrap().to_owned();
    let store = project.store();
    let parent = texts(
        &store,
        &format!("SELECT parent_run_id FROM run WHERE run_id = '{child}'"),
    );
    assert_eq!(parent, [screen["run_id"].as_str().unwrap()]);
    assert_eq!(
        texts(
            &store,
            &format!("SELECT COUNT(*) FROM fast_run WHERE run_id = '{child}'")
        ),
        ["0"],
        "the full check is a normal run"
    );
    assert_eq!(
        texts(
            &store,
            "SELECT child_verdict FROM fast_decision WHERE word = 'changed'"
        ),
        ["confirms"]
    );
    // Only the flagged case went to the full check, never the whole suite.
    let selected = texts(
        &store,
        &format!(
            "SELECT case_id FROM run_item WHERE run_id = '{child}' AND disposition = 'selected'"
        ),
    );
    assert_eq!(selected, ["capacity_budgets/tab_count_ceiling"]);
    // References are frozen: the slower values never became references.
    assert_eq!(texts(&store, "SELECT COUNT(*) FROM fast_reference"), ["24"]);
    // --screen-only prints the full check and runs none.
    let printed = expect(
        project.run(&["measure", "capacity", "--fast", "--screen-only"]),
        1,
        "screen only",
    );
    assert!(stdout(&printed)
        .contains("splens measure capacity --case capacity_budgets/tab_count_ceiling"));
    assert_eq!(
        texts(
            &project.store(),
            "SELECT COUNT(*) FROM run WHERE parent_run_id IS NOT NULL"
        ),
        ["1"]
    );
}

#[test]
fn a_quarantined_first_pass_is_repeated_once_and_only_the_replacement_scored() {
    let project = Project::new();
    expect(
        project.run(&["measure", "capacity", "--fast"]),
        0,
        "first screen",
    );
    // A person re-pins from the screen: its first observations become the
    // references (provisional: a fast run's), the old ones kept.
    let first = project.screen()["run_id"].as_str().unwrap().to_owned();
    let pinned = expect(project.run(&["pin", "--run", &first]), 0, "pin");
    assert!(
        stdout(&pinned).contains("24 superseded"),
        "{}",
        stdout(&pinned)
    );
    let store = project.store();
    assert_eq!(texts(&store, "SELECT COUNT(*) FROM fast_reference"), ["48"]);
    assert_eq!(
        texts(
            &store,
            "SELECT COUNT(*) FROM fast_reference WHERE superseded_by IS NULL AND origin = 'pinned' AND provisional = 1"
        ),
        ["24"]
    );
    // The first pass's hash control moved 1.3x: the block is repeated once
    // after a quiet machine, and the replacement (stable, as before) is
    // scored: nothing is flagged.
    std::fs::write(
        project.path("control.json"),
        r#"[["noisy", 1.3], ["stable", 1.0]]"#,
    )
    .unwrap();
    let output = expect(
        project.run(&["measure", "capacity", "--fast"]),
        0,
        "quarantined",
    );
    let screen = project.screen();
    assert_eq!(
        screen["quarantined"][0]["unit"],
        "capacity",
        "{}",
        stdout(&output)
    );
    assert_eq!(screen["quarantined"][0]["replacement_agreed"], false);
    assert_eq!(screen["passes"].as_array().unwrap().len(), 2);
    assert_eq!(screen["passes"][1]["attempt"], 1);
    assert_eq!(screen["counts"]["expected"], 24);
}

#[test]
fn a_fast_screen_refuses_what_it_cannot_be() {
    let project = Project::new();
    expect(
        project.run(&["measure", "capacity", "--fast", "--require-full"]),
        4,
        "--require-full",
    );
    expect(
        project.run(&[
            "measure",
            "capacity",
            "--fast",
            "--scenario",
            "tab_count_ceiling",
        ]),
        2,
        "--scenario",
    );
    expect(
        project.run(&["measure", "search", "--fast"]),
        2,
        "a reader of results",
    );
    assert!(
        !project.path("perf.db").exists(),
        "refused before anything ran"
    );
}

#[test]
fn every_measuring_run_waits_for_a_quiet_machine_and_says_how_the_control_moved() {
    let project = Project::new();
    let mut busy = quiet();
    busy["cpu_pressure"] = json!("some avg10=23.40 avg60=20.00 avg300=10.00 total=1");
    // Busy twice, then quiet: a normal run waits, cools down, measures.
    std::fs::write(
        project.path("quiet.json"),
        json!([busy.clone(), busy.clone(), quiet()]).to_string(),
    )
    .unwrap();
    let waited = expect(
        project.run(&["measure", "capacity", "--quiet-wait", "5"]),
        0,
        "busy, then quiet",
    );
    let said = String::from_utf8_lossy(&waited.stderr);
    assert!(
        said.contains("waiting for a quiet machine (CPU pressure 23.4%"),
        "{said}"
    );
    assert!(said.contains("Hash control around each producer"), "{said}");
    assert!(said.contains("capacity_report.json"), "{said}");
    // Busy throughout: nothing is timed, exit 3.
    std::fs::write(project.path("quiet.json"), json!([busy]).to_string()).unwrap();
    let refused = expect(
        project.run(&["measure", "capacity", "--quiet-wait", "1"]),
        3,
        "busy throughout",
    );
    assert!(String::from_utf8_lossy(&refused.stderr).contains("did not become quiet"));
    // A fast screen waits the same way.
    expect(
        project.run(&["measure", "capacity", "--fast", "--quiet-wait", "1"]),
        3,
        "a fast screen on a busy machine",
    );
}
