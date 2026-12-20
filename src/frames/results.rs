//! What one launch measured, read from the Criterion directory it owned and
//! the frame report the editor frame bench writes
//! (`SCRATCHPAD_EDITOR_FRAMES_REPORT`).
//!
//! Each case's samples come from Criterion's `sample.json` (iterations and
//! total time per sample); the lens computes its statistic from them, the
//! same way on every side, and keeps Criterion's own estimates beside it.
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// The statistic every comparison uses: the median over a launch's samples
/// of the time per iteration.
pub(crate) const STATISTIC: &str = "median_of_sample_means_ns";

/// One case as one launch measured it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CaseResult {
    pub(crate) id: String,
    pub(crate) iterations: Vec<f64>,
    pub(crate) times_ns: Vec<f64>,
    /// Criterion's mean, its interval and standard deviation, when written.
    pub(crate) mean_ns: Option<f64>,
    pub(crate) mean_interval_ns: Option<(f64, f64)>,
    pub(crate) std_dev_ns: Option<f64>,
    pub(crate) frames: Option<FrameSummary>,
}

impl CaseResult {
    /// Time per iteration of each sample.
    pub(crate) fn per_iteration_ns(&self) -> Vec<f64> {
        self.iterations
            .iter()
            .zip(&self.times_ns)
            .map(|(iterations, time)| time / iterations)
            .collect()
    }

    /// The statistic: the median of [`Self::per_iteration_ns`].
    pub(crate) fn statistic(&self) -> f64 {
        median(&self.per_iteration_ns())
    }

    /// Total measured time, to tell whether the requested window was used.
    pub(crate) fn measured_seconds(&self) -> f64 {
        self.times_ns.iter().sum::<f64>() / 1e9
    }
}

/// The bench's own report of one case's frames.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FrameSummary {
    pub(crate) frame_count: i64,
    pub(crate) p50_ms: Option<f64>,
    pub(crate) p95_ms: Option<f64>,
    pub(crate) p99_ms: Option<f64>,
    pub(crate) max_ms: Option<f64>,
    pub(crate) over_budget: Option<bool>,
    /// Whether the case runs with Markdown on (its measurement contract).
    pub(crate) markdown: Option<bool>,
    pub(crate) markdown_work: Value,
    /// Every Markdown work counter stayed zero (the bench asserts it for
    /// Markdown-off cases and panics otherwise).
    pub(crate) markdown_work_zero: bool,
}

/// The median of `values` (the mean of the middle two for an even count).
pub(crate) fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    if n == 0 {
        return f64::NAN;
    }
    sorted[(n - 1) / 2].midpoint(sorted[n / 2])
}

/// Every case the launch's Criterion directory holds, by Criterion id
/// (`benchmark.json` `full_id`), with the frame report's rows joined.
pub(crate) fn read(criterion_home: &Path, report: &Path) -> Result<BTreeMap<String, CaseResult>> {
    let frames = read_report(report)?;
    let mut cases = BTreeMap::new();
    for entry in walkdir::WalkDir::new(criterion_home)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name() == "benchmark.json")
        .filter(|entry| {
            entry
                .path()
                .parent()
                .is_some_and(|dir| dir.ends_with("new"))
        })
    {
        let mut case = read_case(entry.path().parent().unwrap_or(criterion_home))?;
        case.frames = frames.get(&case.id).cloned();
        cases.insert(case.id.clone(), case);
    }
    Ok(cases)
}

fn json(path: &Path) -> Result<Value> {
    serde_json::from_slice(
        &std::fs::read(path).with_context(|| format!("reading {}", path.display()))?,
    )
    .with_context(|| format!("parsing {}", path.display()))
}

fn numbers(value: &Value) -> Vec<f64> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_f64)
        .collect()
}

fn read_case(directory: &Path) -> Result<CaseResult> {
    let benchmark = json(&directory.join("benchmark.json"))?;
    let id = benchmark["full_id"]
        .as_str()
        .context("benchmark.json has no full_id")?
        .to_owned();
    let sample = json(&directory.join("sample.json"))?;
    let iterations = numbers(&sample["iters"]);
    let times_ns = numbers(&sample["times"]);
    ensure!(
        !iterations.is_empty()
            && iterations.len() == times_ns.len()
            && iterations.iter().all(|n| *n > 0.0)
            && times_ns.iter().all(|t| t.is_finite() && *t > 0.0),
        "{id}: sample.json holds no usable samples"
    );
    let estimates = json(&directory.join("estimates.json")).unwrap_or(Value::Null);
    let bound = |name: &str| estimates["mean"]["confidence_interval"][name].as_f64();
    Ok(CaseResult {
        mean_ns: estimates["mean"]["point_estimate"].as_f64(),
        mean_interval_ns: bound("lower_bound").zip(bound("upper_bound")),
        std_dev_ns: estimates["std_dev"]["point_estimate"].as_f64(),
        id,
        iterations,
        times_ns,
        frames: None,
    })
}

/// The frame report's scenarios by id; none when the bench wrote no report
/// (`frame_budget` writes none).
fn read_report(path: &Path) -> Result<BTreeMap<String, FrameSummary>> {
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let report = json(path)?;
    let mut summaries = BTreeMap::new();
    for scenario in report["scenarios"].as_array().into_iter().flatten() {
        let Some(id) = scenario["scenario_id"].as_str() else {
            continue;
        };
        summaries.insert(id.to_owned(), summary(scenario));
    }
    Ok(summaries)
}

fn summary(scenario: &Value) -> FrameSummary {
    let work = scenario["markdown_work"].clone();
    let zero = work
        .as_array()
        .into_iter()
        .flatten()
        .all(|counter| counter[1].as_f64().unwrap_or(0.0) == 0.0);
    FrameSummary {
        frame_count: scenario["frame_count"].as_i64().unwrap_or(0),
        p50_ms: scenario["p50_ms"].as_f64(),
        p95_ms: scenario["p95_ms"].as_f64(),
        p99_ms: scenario["p99_ms"].as_f64(),
        max_ms: scenario["max_ms"].as_f64(),
        over_budget: scenario["over_budget"].as_bool(),
        markdown: scenario["measurement_contract"]["markdown"].as_bool(),
        markdown_work: work,
        markdown_work_zero: zero,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{median, read};
    use std::path::Path;

    /// Writes Criterion's files for case `id` into `home` as a run would.
    pub(crate) fn write_case(home: &Path, id: &str, per_iteration_ns: &[f64]) {
        let directory = home.join(id.replace('/', "_")).join("new");
        std::fs::create_dir_all(&directory).unwrap();
        let iterations: Vec<f64> = (1..=per_iteration_ns.len()).map(|n| n as f64).collect();
        let times: Vec<f64> = iterations
            .iter()
            .zip(per_iteration_ns)
            .map(|(n, t)| n * t)
            .collect();
        std::fs::write(
            directory.join("sample.json"),
            serde_json::json!({"sampling_mode": "Linear", "iters": iterations, "times": times})
                .to_string(),
        )
        .unwrap();
        std::fs::write(
            directory.join("benchmark.json"),
            serde_json::json!({"full_id": id}).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn samples_give_the_median_time_per_iteration_and_the_report_joins_by_id() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("criterion");
        write_case(&home, "g/a", &[10.0, 30.0, 20.0, 1000.0]);
        write_case(&home, "g/b", &[5.0, 5.0, 5.0]);
        std::fs::create_dir_all(home.join("g_b/base")).unwrap();
        let report = dir.path().join("report.json");
        std::fs::write(
            &report,
            serde_json::json!({"scenarios": [{"scenario_id": "g/a", "frame_count": 12, "p50_ms": 0.2,
                "measurement_contract": {"markdown": false}, "markdown_work": [["blocks", 0]]}]})
            .to_string(),
        )
        .unwrap();
        let cases = read(&home, &report).unwrap();
        assert_eq!(cases.len(), 2);
        assert_eq!(cases["g/a"].statistic(), 25.0);
        assert_eq!(cases["g/b"].statistic(), 5.0);
        let frames = cases["g/a"].frames.as_ref().unwrap();
        assert_eq!(frames.frame_count, 12);
        assert_eq!(frames.markdown, Some(false));
        assert!(frames.markdown_work_zero);
        assert!(cases["g/b"].frames.is_none());
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
    }
}
