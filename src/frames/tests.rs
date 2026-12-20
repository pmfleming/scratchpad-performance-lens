//! `splens measure frames` and `splens plan frames` end to end, in a child
//! process with its own machine lock and store, against a project whose
//! stand-in Cargo "builds" stand-in frame suites.
use super::measure::{measure, plan, FramesArgs};
use super::select::Request;
use super::testing::{bench_named, cargo, config, exit_code, expect, texts, Case, CASES};
use crate::store::Store;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BUDGET: [Case; 2] = [
    Case("scroll_stress_latency/1048576", 3000.0, 1.0, 0.01),
    Case("viewport_extraction_latency/1048576", 200.0, 1.0, 0.01),
];

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let project = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        let root = project.path("project");
        bench_named(&root, "editor_frames", &CASES, None);
        bench_named(&root, "frame_budget", &BUDGET, None);
        cargo(&project.path("bin"));
        config(project.dir.path(), &root);
        std::fs::create_dir_all(project.path("out")).unwrap();
        std::fs::write(project.path("control.json"), r#"["stable"]"#).unwrap();
        let quiet = serde_json::json!([crate::frames::testing::quiet()]);
        std::fs::write(project.path("quiet.json"), quiet.to_string()).unwrap();
        project
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Runs `measure frames` or `plan frames` in a child.
    fn run(&self, command: &str, request: &Request, require_full: bool) -> Output {
        let order = json!({"command": command, "config": self.path("lens.toml"),
            "benches": request.benches, "cases": request.cases, "globs": request.globs,
            "require_full": require_full});
        let path = format!(
            "{}:{}",
            self.path("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new(std::env::current_exe().unwrap())
            .args([
                "frames::tests::child",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("SPLENS_TEST_FRAMES", order.to_string())
            .env("PATH", path)
            .env("XDG_RUNTIME_DIR", self.path("runtime"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("SPLENS_TEST_MACHINE_IDENTITY", "machine-1")
            .env("SPLENS_TEST_CONTROL", self.path("control.json"))
            .env("SPLENS_TEST_CONDITIONS", self.path("quiet.json"))
            .env_remove("SPLENS_MACHINE_LOCK")
            .output()
            .unwrap()
    }

    fn store(&self) -> Store {
        Store::open_existing(&self.path("perf.db")).unwrap()
    }
}

/// The other process of these tests.
#[test]
fn child() {
    let Ok(order) = std::env::var("SPLENS_TEST_FRAMES") else {
        return;
    };
    let order: Value = serde_json::from_str(&order).unwrap();
    let strings =
        |key: &str| -> Vec<String> { serde_json::from_value(order[key].clone()).unwrap() };
    let args = FramesArgs {
        config: Some(PathBuf::from(order["config"].as_str().unwrap())),
        database: None,
        request: Request {
            benches: strings("benches"),
            cases: strings("cases"),
            globs: strings("globs"),
        },
        require_full: order["require_full"].as_bool().unwrap(),
        json: false,
        parent_run_id: None,
        fast: (order["command"] == "fast").then(|| crate::fast::Flags {
            quiet_wait: 2,
            ..crate::fast::Flags::default()
        }),
    };
    let result = if order["command"] == "plan" {
        plan(&args)
    } else {
        measure(&args, Vec::new())
    };
    std::process::exit(result.map_or_else(|error| exit_code(&error), |()| 0));
}

fn artifact(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn a_full_frames_run_measures_every_listed_case_once_with_the_bench_report() {
    let project = Project::new();
    expect(
        project.run("measure", &Request::default(), true),
        0,
        "a full run",
    );
    let root = artifact(&project.path("out/frame_cases.json"));
    assert_eq!(root["kind"], "full");
    assert_eq!(root["listed_cases"], 5);
    assert_eq!(root["cases"].as_array().unwrap().len(), 5);
    assert_eq!(root["purpose"], "development");
    let frames = root["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["criterion_id"] == CASES[0].0)
        .unwrap();
    assert_eq!(frames["frames"]["frame_count"], 100);
    assert_eq!(frames["frames"]["markdown_work_zero"], true);
    assert!(
        (frames["median_ns"].as_f64().unwrap() - 1000.0).abs() < 20.0,
        "{frames}"
    );
    let store = project.store();
    let run = texts(&store, "SELECT run_id FROM run")[0].clone();
    assert!(project
        .path("out/runs")
        .join(&run)
        .join("frame_cases.json")
        .is_file());
    assert_eq!(
        texts(
            &store,
            "SELECT kind || ' ' || status || ' ' || selection FROM run"
        ),
        ["full completed frames"]
    );
    assert_eq!(texts(&store, "SELECT COUNT(*) FROM frame_result"), ["5"]);
    assert_eq!(
        texts(&store, "SELECT COUNT(*) FROM frame_launch"),
        ["2"],
        "one launch per suite"
    );
    let arguments = texts(
        &store,
        "SELECT arguments FROM frame_launch ORDER BY ordinal",
    );
    assert!(
        arguments.iter().all(|a| a == r#"["--bench","--noplot"]"#),
        "{arguments:?}: no filter, suite windows"
    );
    let calls = std::fs::read_to_string(project.path("bin/cargo-calls")).unwrap();
    assert_eq!(calls.lines().count(), 1, "one build: {calls}");
}

#[test]
fn a_filtered_frames_run_is_partial_and_leaves_the_root_alone() {
    let project = Project::new();
    let glob = Request {
        globs: vec!["editor_frame_table_*".into()],
        ..Request::default()
    };
    expect(project.run("measure", &glob, true), 4, "--require-full");
    assert!(!project.path("out/runs").exists(), "nothing measured");
    let output = expect(project.run("measure", &glob, false), 0, "a glob");
    assert!(String::from_utf8_lossy(&output.stdout).contains("PARTIAL: 1 of 5 listed cases run"));
    assert!(!project.path("out/frame_cases.json").exists());
    let store = project.store();
    assert_eq!(texts(&store, "SELECT kind FROM run"), ["partial"]);
    assert_eq!(
        texts(&store, "SELECT arguments FROM frame_launch"),
        [r#"["--bench","--noplot","^(?:editor_frame_table_typing/markdown_table_40x8)$"]"#]
    );
    assert_eq!(
        texts(
            &store,
            "SELECT COUNT(*) FROM frame_item WHERE disposition = 'not_selected'"
        ),
        ["4"]
    );
    let unknown = Request {
        cases: vec!["nope/1".into()],
        ..Request::default()
    };
    expect(
        project.run("measure", &unknown, false),
        2,
        "an unknown case",
    );
}

#[test]
fn plan_frames_prints_what_each_glob_matched_and_times_nothing() {
    let project = Project::new();
    let request = Request {
        benches: vec!["editor_frames".into()],
        globs: vec!["*markdown*".into()],
        ..Request::default()
    };
    let output = expect(project.run("plan", &request, false), 0, "plan");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("--case-glob *markdown*: 2 cases"), "{text}");
    assert!(
        text.contains("development/editor_frames/editor_frame_typing/markdown_prose_off"),
        "{text}"
    );
    assert!(text.contains("partial run, 2 of 5"), "{text}");
    assert!(!project.path("perf.db").exists(), "a plan writes no run");
}

#[test]
fn a_fast_frames_screen_measures_once_and_repeats_only_the_unexpected() {
    let project = Project::new();
    let all = Request::default();
    expect(project.run("fast", &all, true), 4, "--require-full");
    let first = expect(project.run("fast", &all, false), 0, "first screen");
    let text = String::from_utf8_lossy(&first.stdout);
    assert!(text.contains("FAST SCREEN | frames | 5 selected"), "{text}");
    let root = std::fs::metadata(project.path("out/frame_cases.json"));
    assert!(root.is_err(), "the root is never written");
    let store = project.store();
    assert_eq!(
        texts(
            &store,
            "SELECT COUNT(*) FROM fast_reference WHERE origin = 'fast'"
        ),
        ["10"],
        "a median and a status per case, provisional"
    );
    assert_eq!(
        texts(&store, "SELECT COUNT(*) FROM frame_launch"),
        ["2"],
        "one launch per suite"
    );
    // One case twice as slow: repeated alone, changed; the others not again.
    let slow = [
        Case(CASES[0].0, 1000.0, 2.0, 0.01),
        CASES[1].clone(),
        CASES[2].clone(),
    ];
    bench_named(&project.path("project"), "editor_frames", &slow, None);
    let second = expect(project.run("fast", &all, false), 1, "a slower case");
    let text = String::from_utf8_lossy(&second.stdout);
    assert!(
        text.lines()
            .any(|l| l.starts_with("changed") && l.contains(CASES[0].0)),
        "{text}"
    );
    let store = project.store();
    let repeated = texts(
        &store,
        "SELECT COUNT(*) FROM frame_launch l JOIN fast_run f ON f.run_id = l.run_id WHERE l.round = 1",
    );
    assert_eq!(repeated, ["1"], "one repeat launch, of the one suite");
    assert_eq!(
        texts(
            &store,
            "SELECT COUNT(*) FROM run WHERE parent_run_id IS NOT NULL"
        ),
        ["1"],
        "its full check ran as a linked normal frames run"
    );
}
