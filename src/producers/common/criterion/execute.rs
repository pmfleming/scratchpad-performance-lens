//! Running Criterion bench executables directly, as `cargo bench` would.
use super::criterion_dir;
use crate::artifacts::measure_run::{PhaseKind, PhaseOutcome};
use crate::shared;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Runs each suite's bench executable with `--bench`, `--noplot` and `args`,
/// in the order Cargo runs bench targets (by name), stopping at the first
/// failure as `cargo bench` does. `--noplot` only drops Criterion's HTML
/// and SVG report; the JSON the lens reads and the baseline comparison stay.
/// The executable comes from the run's single `cargo bench --no-run`, or
/// from Cargo now when no run built it.
pub(super) fn run_suites(root: &Path, suites: &[&str], args: &[&str], label: &str) -> Result<()> {
    eprintln!("{label}");
    let mut ordered = suites.to_vec();
    ordered.sort_unstable();
    for suite in ordered {
        run_suite(root, suite, args)?;
    }
    Ok(())
}

fn run_suite(root: &Path, suite: &str, args: &[&str]) -> Result<()> {
    let executable = crate::builds::bench(root, suite)?;
    let span = crate::phases::start(PhaseKind::BenchExecutable, suite);
    // Criterion finds its output directory through Cargo when Cargo runs it;
    // name the directory the lens reads instead.
    let status = Command::new(&executable)
        .args(["--bench", "--noplot"])
        .args(args)
        .current_dir(root)
        .env("CRITERION_HOME", criterion_dir(root))
        .stdin(Stdio::null())
        .status()
        .with_context(|| format!("failed to run {}", executable.display()))?;
    span.outcome(if status.success() {
        PhaseOutcome::Ok
    } else {
        PhaseOutcome::Failed
    });
    ensure!(
        status.success(),
        "{} --bench --noplot {} exited with {status}",
        executable.display(),
        args.join(" ")
    );
    Ok(())
}

/// A fresh Criterion case whose mean lies within 10% of its budget.
struct NearBudget {
    suite: String,
    name: String,
    estimates: Value,
}

pub(super) fn repeat_borderline(root: &Path, suites: &[&str], started: f64) -> Result<()> {
    let directory = criterion_dir(root);
    for case in near_budget_cases(root, suites, started)? {
        let archive = directory.join(format!(
            "splens-near-budget-{:.9}-{}.json",
            started,
            crate::provenance::fingerprint(case.name.as_bytes())
        ));
        std::fs::write(
            &archive,
            serde_json::to_vec_pretty(&json!({"name":case.name,"first_estimates":case.estimates}))?,
        )?;
        eprintln!("Repeating borderline benchmark with 50 samples");
        crate::phases::timed_result(PhaseKind::NearBudgetRepeat, case.name.as_str(), || {
            run_suite(root, &case.suite, &[&case.name, "--sample-size", "50"])
        })?;
    }
    Ok(())
}

fn near_budget_cases(root: &Path, suites: &[&str], started: f64) -> Result<Vec<NearBudget>> {
    let metadata = shared::load_benchmark_metadata(root);
    let manifest: Value = std::fs::read(root.join("benches/measurement_manifest.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let directory = criterion_dir(root);
    let mut cases = Vec::new();
    for path in fresh_estimate_paths(&directory, started)? {
        let Some(name) = shared::benchmark_name_from_estimate_path(&directory, &path) else {
            continue;
        };
        let Some(limit) = metadata
            .get(shared::benchmark_key(&name))
            .and_then(shared::authoritative_threshold_ms)
            .filter(|v| *v > 0.0)
        else {
            continue;
        };
        let estimates: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        let near = estimates["mean"]["point_estimate"]
            .as_f64()
            .is_some_and(|ns| (0.9..=1.1).contains(&(ns / 1e6 / limit)));
        let suite = suites
            .iter()
            .find(|suite| manifest["suites"][**suite][shared::benchmark_key(&name)].is_array());
        if let Some(suite) = suite.filter(|_| near) {
            cases.push(NearBudget {
                suite: (*suite).to_owned(),
                name,
                estimates,
            });
        }
    }
    Ok(cases)
}

/// Estimate files Criterion wrote at or after `started`.
pub(super) fn fresh_estimate_paths(directory: &Path, started: f64) -> Result<Vec<PathBuf>> {
    let mut fresh = Vec::new();
    for path in shared::criterion_estimate_paths(directory) {
        let modified = path
            .metadata()?
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs_f64();
        if modified >= started {
            fresh.push(path);
        }
    }
    Ok(fresh)
}
