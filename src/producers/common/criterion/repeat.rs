//! The targeted repeat of a Criterion case whose mean lies within 10% of
//! its budget.
//!
//! The repeat names the case by its exact Criterion id: Criterion reads a
//! bare filter as a regular expression, so `tab_reorder_latency/1000` also
//! selected `tab_reorder_latency/10000`. It asks for 50 samples, but a
//! group-level `sample_size` in the bench source wins over the command line
//! in Criterion 0.8.2 (`BenchmarkConfig::to_complete`), so the samples the
//! repeat actually took are read back from `sample.json`; a repeat that did
//! not get them is reported as such, never as a confirmed result.
use super::criterion_dir;
use super::execute::{fresh_estimate_paths, run_suite};
use crate::artifacts::measure_run::PhaseKind;
use crate::shared;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub(super) const REPEAT_SAMPLES: usize = 50;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RepeatStatus {
    /// The repeat ran and took the requested samples.
    Confirmed,
    /// The repeat ran but took fewer or more samples than requested.
    SampleSizeNotHonoured,
    /// Criterion did not measure the case again.
    NotRerun,
}

/// What the near-budget repeat of one case did.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct RepeatOutcome {
    pub criterion_id: String,
    pub requested_samples: usize,
    pub first_samples: Option<usize>,
    pub observed_samples: Option<usize>,
    pub status: RepeatStatus,
}

/// A fresh Criterion case whose mean lies within 10% of its budget.
struct NearBudget {
    suite: String,
    name: String,
    /// The case's `new` directory.
    directory: PathBuf,
    estimates: Value,
}

/// Repeats every fresh near-budget case of `suites` with 50 samples,
/// archiving its first estimates, and returns what each repeat did by name.
pub(super) fn repeat_borderline(
    root: &Path,
    suites: &[&str],
    started: f64,
) -> Result<Vec<(String, RepeatOutcome)>> {
    let mut outcomes = Vec::new();
    for case in near_budget_cases(root, suites, started)? {
        archive_first(root, &case, started)?;
        eprintln!("Repeating borderline benchmark with {REPEAT_SAMPLES} samples");
        let outcome =
            crate::phases::timed_result(PhaseKind::NearBudgetRepeat, case.name.as_str(), || {
                repeat(root, &case)
            })?;
        if outcome.status != RepeatStatus::Confirmed {
            eprintln!(
                "Near-budget repeat of {} is not confirmed: {:?}, {:?} of {REPEAT_SAMPLES} samples",
                case.name, outcome.status, outcome.observed_samples
            );
        }
        outcomes.push((case.name, outcome));
    }
    Ok(outcomes)
}

fn archive_first(root: &Path, case: &NearBudget, started: f64) -> Result<()> {
    let archive = criterion_dir(root).join(format!(
        "splens-near-budget-{:.9}-{}.json",
        started,
        crate::provenance::fingerprint(case.name.as_bytes())
    ));
    std::fs::write(
        &archive,
        serde_json::to_vec_pretty(&json!({"name":case.name,"first_estimates":case.estimates}))?,
    )?;
    Ok(())
}

fn repeat(root: &Path, case: &NearBudget) -> Result<RepeatOutcome> {
    // The id Criterion itself recorded; the directory name is a sanitised copy.
    let criterion_id = read_json(&case.directory.join("benchmark.json"))["full_id"]
        .as_str()
        .map_or_else(|| case.name.clone(), str::to_owned);
    let first_samples = sample_count(&case.directory);
    let started = std::time::SystemTime::now();
    let samples = REPEAT_SAMPLES.to_string();
    run_suite(
        root,
        &case.suite,
        &["--exact", &criterion_id, "--sample-size", &samples],
    )?;
    let rerun = std::fs::metadata(case.directory.join("sample.json"))
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| modified >= started);
    let observed_samples = sample_count(&case.directory).filter(|_| rerun);
    Ok(RepeatOutcome {
        criterion_id,
        requested_samples: REPEAT_SAMPLES,
        first_samples,
        observed_samples,
        status: match observed_samples {
            None => RepeatStatus::NotRerun,
            Some(REPEAT_SAMPLES) => RepeatStatus::Confirmed,
            Some(_) => RepeatStatus::SampleSizeNotHonoured,
        },
    })
}

fn read_json(path: &Path) -> Value {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The number of samples in the case's `sample.json`.
fn sample_count(directory: &Path) -> Option<usize> {
    read_json(&directory.join("sample.json"))["iters"]
        .as_array()
        .map(Vec::len)
}

fn near_budget_cases(root: &Path, suites: &[&str], started: f64) -> Result<Vec<NearBudget>> {
    let metadata = shared::load_benchmark_metadata(root);
    let manifest = read_json(&root.join("benches/measurement_manifest.json"));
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
        let estimates = read_json(&path);
        let near = estimates["mean"]["point_estimate"]
            .as_f64()
            .is_some_and(|ns| (0.9..=1.1).contains(&(ns / 1e6 / limit)));
        let suite = suites
            .iter()
            .find(|suite| manifest["suites"][**suite][shared::benchmark_key(&name)].is_array());
        if let (Some(suite), true) = (suite, near) {
            cases.push(NearBudget {
                suite: (*suite).to_owned(),
                directory: path.parent().map(Path::to_owned).unwrap_or_default(),
                name,
                estimates,
            });
        }
    }
    Ok(cases)
}

#[cfg(all(test, unix))]
mod tests {
    use super::{repeat_borderline, RepeatStatus};
    use serde_json::json;
    use std::path::Path;

    /// A stand-in bench executable: it logs its arguments and writes the
    /// `sample.json` of the `--exact` case, taking `--sample-size` samples
    /// but never more than the cap in `cap`, as a group-level
    /// `sample_size` would.
    fn stand_in(dir: &Path) -> anyhow::Result<std::path::PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("bench");
        std::fs::write(
            &path,
            format!(
                r#"#!/bin/sh
echo "$*" >> '{dir}/args'
while [ $# -gt 0 ]; do
  case "$1" in --exact) id="$2"; shift ;; --sample-size) n="$2"; shift ;; esac
  shift
done
cap=$(cat '{dir}/cap'); [ "$n" -gt "$cap" ] && n=$cap
printf '{{"iters":[%s]}}' "$(seq -s, 1 "$n")" > "$CRITERION_HOME/$id/new/sample.json"
"#,
                dir = dir.display()
            ),
        )?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    fn case(root: &Path, name: &str, mean_ns: f64) -> anyhow::Result<()> {
        let new = root.join("target/criterion").join(name).join("new");
        std::fs::create_dir_all(&new)?;
        std::fs::write(
            new.join("estimates.json"),
            json!({"mean":{"point_estimate":mean_ns}}).to_string(),
        )?;
        std::fs::write(
            new.join("sample.json"),
            json!({"iters": vec![1.0; 10]}).to_string(),
        )?;
        std::fs::write(
            new.join("benchmark.json"),
            json!({"full_id":name}).to_string(),
        )?;
        Ok(())
    }

    #[test]
    fn the_repeat_selects_one_exact_case_and_reports_the_samples_it_got() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path();
        std::fs::create_dir(root.join("benches"))?;
        std::fs::write(
            root.join("benches/measurement_manifest.json"),
            json!({"suites":{"fixture":{"tab_reorder_latency":[1000, 10000]}}}).to_string(),
        )?;
        // A 10 ns budget: /1000 at 10 ns is near it, /10000 at 1 ns is not.
        std::fs::write(
            root.join("benches/benchmark_targets.json"),
            json!({"tab_reorder_latency":{"threshold_ms":0.00001}}).to_string(),
        )?;
        case(root, "tab_reorder_latency/1000", 10.0)?;
        case(root, "tab_reorder_latency/10000", 1.0)?;
        let bench = stand_in(root)?;
        let repeat = |cap: usize| {
            std::fs::write(root.join("cap"), cap.to_string()).unwrap();
            crate::builds::with_run_builds(root, || {
                crate::builds::register_bench(root, "fixture", bench.clone());
                repeat_borderline(root, &["fixture"], 0.0).unwrap()
            })
        };
        let capped = repeat(10);
        assert_eq!(capped.len(), 1);
        let (name, outcome) = &capped[0];
        assert_eq!(name, "tab_reorder_latency/1000");
        assert_eq!(outcome.status, RepeatStatus::SampleSizeNotHonoured);
        assert_eq!(outcome.observed_samples, Some(10));
        assert_eq!(
            std::fs::read_to_string(root.join("args"))?.trim(),
            "--bench --noplot --exact tab_reorder_latency/1000 --sample-size 50"
        );
        let honoured = repeat(50);
        assert_eq!(honoured[0].1.status, RepeatStatus::Confirmed);
        assert_eq!(honoured[0].1.first_samples, Some(10));
        assert_eq!(honoured[0].1.observed_samples, Some(50));
        // The longer id was never selected.
        let other = root.join("target/criterion/tab_reorder_latency/10000/new/sample.json");
        assert_eq!(
            std::fs::read_to_string(other)?,
            json!({"iters": vec![1.0; 10]}).to_string()
        );
        Ok(())
    }
}
