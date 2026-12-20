//! `splens ab` end to end, with stand-in bench executables (shell scripts
//! that list their cases as Criterion does and, for a run, write Criterion's
//! `sample.json` and `benchmark.json` for each selected case: 10 samples
//! around a set time per iteration, with seeded noise, a factor per case,
//! and optionally a drift that grows with every launch).
//!
//! Each run is a child process of this test binary with a machine lock, a
//! store and readings of its own, so it never waits for or blocks the real
//! lock and can be stopped at a named point as a crash would stop it.
use crate::frames::testing::{
    bench, bench_named, cargo, config, exit_code, expect, explain, quiet, texts, Case, CASES,
};
use crate::store::Store;
use clap::Parser;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A place for runs: a project, a config, a store and the readings a child
/// sees (quiet, a stable control) unless a test changes them.
struct Lab {
    dir: tempfile::TempDir,
}

impl Lab {
    fn new() -> Self {
        let lab = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir_all(lab.path("project")).unwrap();
        config(lab.dir.path(), &lab.path("project"));
        lab.readings("conditions.json", &[quiet()]);
        lab.readings("control.json", &[json!("stable")]);
        lab
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn readings(&self, name: &str, values: &[Value]) {
        std::fs::write(self.path(name), json!(values).to_string()).unwrap();
        let _ = std::fs::remove_file(self.path(name).with_extension("count"));
    }

    /// Runs `splens ab ARGS --config …` in a child.
    fn ab<S: AsRef<str>>(&self, args: &[S], environment: &[(&str, &str)]) -> Output {
        let mut all: Vec<String> = args.iter().map(|a| a.as_ref().to_owned()).collect();
        all.extend([
            "--config".into(),
            self.path("lens.toml").display().to_string(),
        ]);
        all.extend(["--quiet-wait".into(), "2".into()]);
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "ab::tests::child",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("SPLENS_TEST_AB_ARGS", json!(all).to_string())
            .env("XDG_RUNTIME_DIR", self.path("runtime"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env_remove("SPLENS_MACHINE_LOCK")
            .env("SPLENS_TEST_CONDITIONS", self.path("conditions.json"))
            .env("SPLENS_TEST_CONTROL", self.path("control.json"))
            .env("SPLENS_TEST_MACHINE_IDENTITY", "machine-1");
        for (name, value) in environment {
            command.env(name, value);
        }
        command.output().unwrap()
    }

    /// [`Lab::ab`], expecting exit status `code`; returns the newest
    /// artifact and the output.
    fn expect<S: AsRef<str>>(
        &self,
        args: &[S],
        environment: &[(&str, &str)],
        code: i32,
    ) -> (Value, Output) {
        let output = expect(self.ab(args, environment), code, "ab");
        (self.artifact(), output)
    }

    fn store(&self) -> Store {
        Store::open_existing(&self.path("perf.db")).unwrap()
    }

    /// The artifact of the newest A/B run.
    fn artifact(&self) -> Value {
        let run = self.runs().pop().unwrap();
        let path = self
            .path("out")
            .join("runs")
            .join(run)
            .join("ab_comparison.json");
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn runs(&self) -> Vec<String> {
        texts(
            &self.store(),
            "SELECT run_id FROM run WHERE selection = 'ab' ORDER BY started_at",
        )
    }

    /// The first column of `sql`, whose `?` is the run's id.
    fn of(&self, run: &str, sql: &str) -> Vec<String> {
        texts(&self.store(), &sql.replace('?', &format!("'{run}'")))
    }
}

/// Another job competes for the CPUs; storage is busy too.
fn busy() -> Value {
    let mut busy = quiet();
    busy["cpu_pressure"] = json!("some avg10=23.40 avg60=20.00 avg300=10.00 total=1");
    busy["io_pressure"] = json!("some avg10=53.37 avg60=53.36 avg300=50.72 total=1");
    busy
}

/// Only I/O pressure is high (kernel workers can hold it there).
fn io_only() -> Value {
    let mut reading = quiet();
    reading["io_pressure"] = busy()["io_pressure"].clone();
    reading
}

/// The side arguments for prebuilt `base` and `candidate`, each case in a
/// block of its own.
fn sides(base: &Path, candidate: &Path) -> Vec<String> {
    let exe = |path: &Path| format!("editor_frames={}", path.display());
    vec![
        "--base-exe".into(),
        exe(base),
        "--candidate-exe".into(),
        exe(candidate),
        "--block-seconds".into(),
        "0.001".into(),
    ]
}

fn with(args: &[String], more: &[&str]) -> Vec<String> {
    args.iter()
        .cloned()
        .chain(more.iter().map(|m| (*m).to_owned()))
        .collect()
}

/// The other process of these tests: one `splens ab` run.
#[test]
fn child() {
    #[derive(Parser)]
    struct Wrap {
        #[command(flatten)]
        ab: super::AbArgs,
    }
    let Ok(args) = std::env::var("SPLENS_TEST_AB_ARGS") else {
        return;
    };
    let args: Vec<String> = serde_json::from_str(&args).unwrap();
    let code = match Wrap::try_parse_from(std::iter::once("ab".to_owned()).chain(args.clone())) {
        Err(error) => {
            eprintln!("{error}");
            2
        }
        Ok(wrap) if wrap.ab.fast => {
            super::fast::run(&wrap.ab, args).map_or_else(|error| exit_code(&error), |()| 0)
        }
        Ok(wrap) => super::run::run(&wrap.ab, args).map_or_else(|error| exit_code(&error), |()| 0),
    };
    std::process::exit(code);
}

fn cases(artifact: &Value) -> &Vec<Value> {
    artifact["cases"].as_array().unwrap()
}

fn case<'a>(artifact: &'a Value, id: &str) -> &'a Value {
    cases(artifact)
        .iter()
        .find(|c| c["criterion_id"] == id)
        .unwrap()
}

#[test]
fn a_against_a_is_same_for_every_case_and_becomes_the_threshold_history() {
    let lab = Lab::new();
    let a = bench(&lab.path("a"), &CASES, None);
    let args = with(&sides(&a, &a), &["--seed", "7"]);
    let (artifact, _) = lab.expect(&args, &[], 0);
    assert!(
        cases(&artifact).iter().all(|c| c["verdict"] == "same"),
        "{artifact:#}"
    );
    // Without history one round leaves one degree of freedom: a case is
    // decided after one round only when its two launch pairs agree closely.
    assert!(
        cases(&artifact)
            .iter()
            .all(|c| c["rounds"] == 1 || c["rounds"] == 2),
        "{artifact:#}"
    );
    assert_eq!(artifact["purpose"], "ab");
    assert!(artifact["note"]
        .as_str()
        .unwrap()
        .contains("not promise evidence"));
    assert!(cases(&artifact)[0]["threshold_source"]
        .as_str()
        .unwrap()
        .contains("no A-against-A history"));
    let store = lab.store();
    assert_eq!(
        texts(&store, "SELECT kind || ' ' || status FROM run"),
        ["partial completed"]
    );
    assert_eq!(texts(&store, "SELECT COUNT(*) FROM ab_verdict"), ["3"]);
    let arguments = texts(
        &store,
        "SELECT arguments FROM frame_launch ORDER BY ordinal LIMIT 1",
    );
    assert!(
        arguments[0].contains("--warm-up-time") && arguments[0].contains("--noplot"),
        "{arguments:?}"
    );
    // The same seed draws the same orders; the next run's threshold comes
    // from this run's A-against-A spread.
    let (second, _) = lab.expect(&args, &[], 0);
    let runs = lab.runs();
    let orders = "SELECT schedule FROM ab_block WHERE run_id = ? AND round = 0 AND attempt = 0 ORDER BY block";
    assert_eq!(lab.of(&runs[0], orders), lab.of(&runs[1], orders));
    let source = cases(&second)[0]["threshold_source"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(source.contains("A-against-A spread"), "{source}");
    // The first run's spread was well under 1%: the floor is the threshold.
    assert!(
        cases(&second)
            .iter()
            .all(|c| c["verdict"] == "same" && c["threshold"] == 0.01),
        "{second:#}"
    );
    let store = lab.store();
    assert_eq!(
        texts(&store, "SELECT COUNT(*) FROM run WHERE seal IS NULL"),
        ["0"],
        "finished runs are sealed"
    );
    assert!(crate::store::check::check(&store).unwrap().is_empty());
}

/// A base with the standard cases and a candidate whose case `index` is
/// `factor` times slower.
fn slowed(lab: &Lab, index: usize, factor: f64) -> (PathBuf, PathBuf) {
    let mut slower = CASES.to_vec();
    slower[index].2 = factor;
    (
        bench(&lab.path("a"), &CASES, None),
        bench(&lab.path("b"), &slower, None),
    )
}

#[test]
fn a_known_slowdown_is_slower_near_its_size_and_the_rest_same() {
    let lab = Lab::new();
    let (a, b) = slowed(&lab, 1, 1.10);
    let (artifact, output) = lab.expect(&sides(&a, &b), &[], 1);
    let first = &cases(&artifact)[0];
    assert_eq!(first["criterion_id"], CASES[1].0, "sorted by effect");
    assert_eq!(first["verdict"], "slower");
    assert!(
        (first["ratio"].as_f64().unwrap() - 1.10).abs() < 0.02,
        "{first}"
    );
    assert_eq!(artifact["counts"]["same"], 2, "{artifact:#}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("verdicts: same 2, slower 1"));
}

#[test]
fn drift_within_a_round_cancels_and_shows_in_the_two_orders() {
    let lab = Lab::new();
    let counter = lab.path("drift");
    let a = bench(&lab.path("a"), &CASES, Some((&counter, 0.05)));
    let b = bench(&lab.path("b"), &CASES, Some((&counter, 0.05)));
    let (artifact, _) = lab.expect(&with(&sides(&a, &b), &["--rounds", "1"]), &[], 0);
    for case in cases(&artifact) {
        assert!(
            (case["ratio"].as_f64().unwrap() - 1.0).abs() < 0.01,
            "{case}"
        );
        assert!(case["base_first_ratio"].as_f64().unwrap() > 1.02, "{case}");
        assert!(
            case["candidate_first_ratio"].as_f64().unwrap() < 0.98,
            "{case}"
        );
    }
    assert_eq!(artifact["orders_disagree"].as_array().unwrap().len(), 3);
}

#[test]
fn missing_unknown_and_empty_selections_say_so() {
    let lab = Lab::new();
    let a = bench(&lab.path("a"), &CASES, None);
    let mut more = CASES.to_vec();
    more.push(Case(
        "editor_frame_table_jump/adjacent_tables_40x8",
        900.0,
        1.0,
        0.01,
    ));
    let b = bench(&lab.path("b"), &more, None);
    let both = sides(&a, &b);
    let (artifact, _) = lab.expect(&both, &[], 3);
    assert_eq!(artifact["missing"][0]["listed_by"], "candidate");
    assert_eq!(cases(&artifact).len(), 3, "the rest is compared");
    let missing =
        "SELECT criterion_id FROM frame_item WHERE run_id = ? AND disposition = 'missing'";
    assert_eq!(lab.of(&lab.runs()[0], missing), [more[3].0]);
    lab.expect(&with(&both, &["--allow-missing"]), &[], 0);
    for (flag, value) in [
        ("--case", "editor_frame_scroll/nope"),
        ("--case-glob", "nothing_*"),
        ("--bench", "search_speed"),
    ] {
        expect(lab.ab(&with(&both, &[flag, value]), &[]), 2, flag);
    }
    let glob = ["--case-glob", "editor_frame_table_*", "--allow-missing"];
    let (artifact, _) = lab.expect(&with(&both, &glob), &[], 0);
    assert_eq!(cases(&artifact).len(), 1, "only the table case both list");
    assert_eq!(
        artifact["missing"].as_array().unwrap().len(),
        1,
        "the jump case matched the glob"
    );
}

#[test]
fn the_undecided_rule_stops_at_the_cap() {
    let lab = Lab::new();
    let mut noisy = CASES.to_vec();
    noisy[0].3 = 0.9;
    let a = bench(&lab.path("a"), &noisy, None);
    let b = bench(&lab.path("b"), &noisy, None);
    let (artifact, _) = lab.expect(
        &with(&sides(&a, &b), &["--rounds", "3", "--seed", "5"]),
        &[],
        0,
    );
    let wide = case(&artifact, CASES[0].0);
    assert_eq!(wide["verdict"], "undecided", "{wide}");
    assert_eq!(wide["rounds"], 3, "{wide}");
    let decided = cases(&artifact)
        .iter()
        .filter(|c| c["criterion_id"] != CASES[0].0);
    assert!(decided
        .into_iter()
        .all(|c| c["rounds"] != 3 && c["verdict"] == "same"));
    let (capped, _) = lab.expect(&with(&sides(&a, &b), &["--rounds", "1"]), &[], 0);
    assert!(cases(&capped).iter().all(|c| c["rounds"] == 1));
}

#[test]
fn a_noisy_control_repeats_the_block_once_and_twice_is_not_usable() {
    let lab = Lab::new();
    let a = bench(&lab.path("a"), &CASES[..1], None);
    lab.readings("control.json", &[json!("noisy"), json!("stable")]);
    lab.expect(&sides(&a, &a), &[], 0);
    let attempts = "SELECT attempt || ':' || control_status || ':' || used FROM ab_block WHERE run_id = ? AND round = 0 ORDER BY attempt";
    assert_eq!(
        lab.of(&lab.runs()[0], attempts),
        ["0:noisy:0", "1:stable:1"],
        "both kept, the repeat used"
    );
    lab.readings("control.json", &[json!("noisy")]);
    let (artifact, _) = lab.expect(&sides(&a, &a), &[], 3);
    assert!(artifact["status"]["reasons"][0]
        .as_str()
        .unwrap()
        .contains("noisy"));
}

#[test]
fn a_machine_that_stays_busy_ends_the_run_with_exit_3_after_saying_why() {
    let lab = Lab::new();
    let a = bench(&lab.path("a"), &CASES[..1], None);
    lab.readings("conditions.json", &[busy(), busy(), quiet()]);
    let (_, waited) = lab.expect(&sides(&a, &a), &[], 0);
    let said = String::from_utf8_lossy(&waited.stderr);
    assert!(
        said.contains("waiting for a quiet machine (CPU pressure 23.4%"),
        "{said}"
    );
    lab.readings("conditions.json", &[busy()]);
    let (artifact, _) = lab.expect(&sides(&a, &a), &[], 3);
    let reason = artifact["status"]["reasons"][0].as_str().unwrap();
    assert!(reason.contains("did not become quiet"), "{reason}");
    let newest = lab.runs().pop().unwrap();
    assert_eq!(
        lab.of(&newest, "SELECT status FROM run WHERE run_id = ?"),
        ["failed"]
    );
    // I/O pressure alone is recorded; it holds the run only with a limit.
    lab.readings("conditions.json", &[io_only()]);
    lab.expect(&sides(&a, &a), &[], 0);
    let limited = with(&sides(&a, &a), &["--io-pressure-limit", "10"]);
    let (artifact, _) = lab.expect(&limited, &[], 3);
    let reason = artifact["status"]["reasons"][0].as_str().unwrap();
    assert!(reason.contains("I/O pressure 53.4% > 10%"), "{reason}");
}

/// Runs until the fault; returns the interrupted run's id.
fn interrupted(lab: &Lab, args: &[String], fault: &str) -> String {
    expect(lab.ab(args, &[("SPLENS_TEST_AB_FAULT", fault)]), 86, fault);
    lab.runs().pop().unwrap()
}

#[test]
fn resume_carries_complete_blocks_only() {
    let lab = Lab::new();
    let (a, b) = slowed(&lab, 2, 1.2);
    let args = sides(&a, &b);
    for (fault, carried) in [
        ("after-block:0:0", 1),
        ("inside-block:1:0", 1),
        ("after-block:1:0", 2),
    ] {
        let old = interrupted(&lab, &args, fault);
        let (artifact, _) = lab.expect(&with(&args, &["--resume", &old]), &[], 1);
        assert_eq!(artifact["resumed_from"], old.as_str());
        assert_eq!(
            artifact["carried"].as_array().unwrap().len(),
            carried,
            "{fault}: {artifact:#}"
        );
        assert_eq!(artifact["spans_boot"], false);
        let run = lab.runs().pop().unwrap();
        let attempts = lab.of(&run, "SELECT COUNT(*) FROM ab_block WHERE run_id = ?");
        assert_eq!(
            artifact["launches"].to_string(),
            (4 * attempts[0].parse::<usize>().unwrap()).to_string(),
            "{fault}: four launches an attempt, carried or run"
        );
        assert_eq!(artifact["counts"]["slower"], 1, "{fault}");
        assert_eq!(
            lab.of(&old, "SELECT status FROM run WHERE run_id = ?"),
            ["abandoned"]
        );
    }
}

#[test]
fn a_changed_executable_window_or_machine_carries_nothing() {
    let lab = Lab::new();
    let a = bench(&lab.path("a"), &CASES, None);
    let old = interrupted(&lab, &sides(&a, &a), "after-block:1:0");
    let b = bench(&lab.path("b"), &CASES[..], Some((&lab.path("unused"), 0.0)));
    for (args, environment, why) in [
        (sides(&a, &b), vec![], "candidate executables"),
        (with(&sides(&a, &a), &["--full-windows"]), vec![], "windows"),
        (
            sides(&a, &a),
            vec![("SPLENS_TEST_MACHINE_IDENTITY", "machine-2")],
            "machine identity",
        ),
    ] {
        let (artifact, output) = lab.expect(&with(&args, &["--resume", &old]), &environment, 0);
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(why),
            "{why}: {}",
            explain(&output)
        );
        assert_eq!(artifact["carried"].as_array().unwrap().len(), 0, "{why}");
    }
}

/// Both suites' stand-ins in `dir`, as a checkout would build them.
fn checkout(dir: &Path) {
    bench(dir, &CASES, None);
    let budget = [Case("scroll_stress_latency/1048576", 3000.0, 1.0, 0.01)];
    bench_named(dir, "frame_budget", &budget, None);
}

fn git(root: &Path, args: &[&str]) {
    let output = crate::shared::run_command(root, &[&["git"], args].concat()).unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        explain(&output)
    );
}

#[test]
fn sides_given_as_checkouts_or_revisions_are_built_through_cargo() {
    let lab = Lab::new();
    let bin = cargo(&lab.path("bin"));
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let environment = [("PATH", path.as_str())];
    checkout(&lab.path("base"));
    checkout(&lab.path("candidate"));
    let base = lab.path("base").display().to_string();
    let candidate = lab.path("candidate").display().to_string();
    let dirs = [
        "--base",
        &base,
        "--candidate",
        &candidate,
        "--bench",
        "editor_frames",
    ];
    let (artifact, _) = lab.expect(&dirs, &environment, 0);
    assert_eq!(cases(&artifact).len(), 3, "editor_frames only");
    assert!(artifact["base"]["origin"]["checkout"]
        .as_str()
        .unwrap()
        .ends_with("base"));
    // A revision is built in a checkout the lens makes once and reuses.
    let project = lab.path("project");
    checkout(&project);
    git(&project, &["init", "-q"]);
    git(&project, &["add", "-A"]);
    git(
        &project,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "suites",
        ],
    );
    let checkouts = lab.path("checkouts").display().to_string();
    let revisions = [
        "--base",
        "HEAD",
        "--candidate",
        "HEAD",
        "--bench",
        "editor_frames",
        "--checkouts",
        &checkouts,
    ];
    let (first, _) = lab.expect(&revisions, &environment, 0);
    assert_eq!(first["base"]["origin"]["made_by_lens"], true);
    let (second, _) = lab.expect(&revisions, &environment, 0);
    assert_eq!(second["candidate"]["origin"]["made_by_lens"], false);
    let calls = std::fs::read_to_string(lab.path("bin/cargo-calls")).unwrap();
    let shared_target = format!("--target-dir {checkouts}/target");
    assert!(
        calls
            .lines()
            .filter(|line| line.contains(&shared_target))
            .count()
            >= 2,
        "{calls}"
    );
    let refused = lab.ab(
        &["--base", "no-such-revision", "--candidate", "HEAD"],
        &environment,
    );
    expect(refused, 2, "an unknown revision");
}

/// The newest fast screen's `fast-screen.json`.
fn fast_screen(lab: &Lab) -> Value {
    let run = texts(
        &lab.store(),
        "SELECT f.run_id FROM fast_run f JOIN run r ON r.run_id = f.run_id ORDER BY r.started_at DESC LIMIT 1",
    )
    .remove(0);
    let path = lab.path("out/runs").join(run).join("fast-screen.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn a_fast_ab_screen_takes_one_pair_per_block_and_checks_what_stays() {
    let lab = Lab::new();
    let (a, b) = slowed(&lab, 1, 1.5);
    // A against A: one pair per block, nothing unexpected.
    let fast = |base: &Path, candidate: &Path| with(&sides(base, candidate), &["--fast"]);
    expect(lab.ab(&fast(&a, &a), &[]), 0, "A against A");
    let screen = fast_screen(&lab);
    assert_eq!(screen["passes"].as_array().unwrap().len(), 3, "{screen:#}");
    assert_eq!(screen["counts"]["expected"], 6);
    assert_eq!(
        lab.of(
            screen["run_id"].as_str().unwrap(),
            "SELECT COUNT(*) FROM frame_launch WHERE run_id = ?"
        ),
        ["6"]
    );
    // A against B, one case 50% slower: its pair again in the mirrored
    // order, changed, and a full-window ABBA round of it confirms.
    expect(lab.ab(&fast(&a, &b), &[]), 1, "a slower case");
    let screen = fast_screen(&lab);
    let row = screen["rows"][0].clone();
    assert_eq!(
        row["case_id"],
        format!("development/editor_frames/{}", CASES[1].0),
        "{screen:#}"
    );
    assert_eq!(
        (row["word"].as_str(), row["side"].as_str()),
        (Some("changed"), Some("slower"))
    );
    assert_eq!(row["child"]["verdict"], "confirms", "{row:#}");
    let run = screen["run_id"].as_str().unwrap();
    let child = lab
        .of(run, "SELECT run_id FROM run WHERE parent_run_id = ?")
        .remove(0);
    assert_eq!(
        lab.of(&child, "SELECT COUNT(*) FROM ab_verdict WHERE run_id = ?"),
        ["1"],
        "only the flagged case"
    );
    // A fast screen is never resumed.
    expect(
        lab.ab(&with(&sides(&a, &b), &["--resume", run]), &[]),
        2,
        "resume a fast run",
    );
}
