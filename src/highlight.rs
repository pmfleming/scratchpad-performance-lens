//! Failures by the declared factor: every gate measured at the project's
//! `decided_failure_factor` times its budget or more, whether the lens
//! stopped its launch (probe scenarios) or could not stop it but measured
//! it (Criterion latency cases, search workflows, frame probes). Each entry
//! names the promises resting on the gate, the workload, the measured
//! value, the budget, the multiple, whether the launch was stopped and the
//! larger workloads not attempted. Nothing is highlighted when the project
//! declares no factor, and the outputs say so.
use crate::artifacts::factor_failures::{FactorFailure, FactorFailures};
use crate::fast::observe::{raw_events, scenarios};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The project's factor for `budget` (its own, else the top-level one).
fn factor_of(manifest: &Value, budget: &Value) -> Option<f64> {
    budget["decided_failure_factor"]
        .as_f64()
        .or_else(|| manifest["decided_failure_factor"].as_f64())
        .filter(|factor| *factor > 1.0)
}

/// Whether the project declares a factor anywhere.
pub(crate) fn declared(manifest: &Value) -> bool {
    let entries = |section: &str| {
        manifest[section].as_object().is_some_and(|budgets| {
            budgets
                .values()
                .any(|b| b["decided_failure_factor"].is_number())
        })
    };
    manifest["decided_failure_factor"].is_number()
        || entries("capacity_budgets")
        || entries("resource_budgets")
}

/// The gates of `artifacts` (file name and content) failing by the factor.
/// `promises` gives the promises resting on each inventory case.
pub(crate) fn find(
    artifacts: &[(String, Value)],
    manifest: &Value,
    promises: &BTreeMap<String, BTreeSet<String>>,
) -> FactorFailures {
    let declared = declared(manifest);
    let top = manifest["decided_failure_factor"]
        .as_f64()
        .filter(|factor| *factor > 1.0);
    let mut entries = Vec::new();
    if declared {
        for (name, artifact) in artifacts {
            entries.extend(of_artifact(name, artifact, manifest));
        }
    }
    for entry in &mut entries {
        entry.promises = promises
            .get(&entry.gate)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
    }
    entries.sort_by(|a, b| b.multiple.total_cmp(&a.multiple));
    FactorFailures {
        factor: top,
        declared,
        entries,
    }
}

fn of_artifact(name: &str, artifact: &Value, manifest: &Value) -> Vec<FactorFailure> {
    let top = factor_of(manifest, &Value::Null);
    match name {
        "capacity_report.json" => probes(artifact, "capacity_budgets", manifest),
        "resource_profiles.json" => probes(artifact, "resource_budgets", manifest),
        "slowspots.json" | "search_speed.json" => {
            top.map_or_else(Vec::new, |f| criterion(artifact, f))
        }
        "search_workflow_metrics.json" => top.map_or_else(Vec::new, |f| workflows(artifact, f)),
        "frame_metrics.json" => top.map_or_else(Vec::new, |f| frames(artifact, f)),
        _ => Vec::new(),
    }
}

fn entry(
    gate: String,
    metric: &str,
    (value, budget, unit): (f64, f64, &str),
    factor: f64,
) -> FactorFailure {
    FactorFailure {
        promises: Vec::new(),
        gate,
        workload: None,
        metric: metric.to_owned(),
        value,
        budget,
        unit: unit.to_owned(),
        multiple: value / budget,
        factor,
        stopped: false,
        timed_out: false,
        not_attempted: None,
    }
}

/// An entry when `value` is at `factor` times `budget` (in ms) or more.
fn over(
    gate: String,
    metric: &str,
    (value, budget): (Option<f64>, Option<f64>),
    factor: f64,
) -> Option<FactorFailure> {
    let (value, budget) = (value?, budget.filter(|b| *b > 0.0)?);
    (value >= factor * budget).then(|| entry(gate, metric, (value, budget, "ms"), factor))
}

fn criterion(rows: &Value, factor: f64) -> Vec<FactorFailure> {
    let mut seen = BTreeSet::new();
    rows.as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let name = row["name"].as_str()?;
            let mean = row["mean_ns"].as_f64().map(|ns| ns / 1e6);
            let found = over(
                format!("criterion/{name}"),
                "mean",
                (mean, row["threshold_ms"].as_f64()),
                factor,
            )?;
            seen.insert(name.to_owned()).then_some(found)
        })
        .collect()
}

fn workflows(artifact: &Value, factor: f64) -> Vec<FactorFailure> {
    scenarios(artifact, "benchmark_key")
        .filter_map(|(key, row)| {
            let measured = (row["median_ms"].as_f64(), row["threshold_ms"].as_f64());
            let mut e = over(
                format!("probe_measurements/{key}"),
                "median",
                measured,
                factor,
            )?;
            e.workload = row["name"]
                .as_str()
                .and_then(|n| n.split('/').nth(1)?.parse().ok());
            Some(e)
        })
        .collect()
}

fn frames(artifact: &Value, factor: f64) -> Vec<FactorFailure> {
    let mut out = Vec::new();
    for (id, row) in scenarios(artifact, "scenario_id") {
        let (key, parameter) = id.split_once('/').unwrap_or((id, ""));
        for (metric, budget) in [("p95_ms", "budget_ms"), ("p99_ms", "p99_budget_ms")] {
            let measured = (row[metric].as_f64(), row[budget].as_f64());
            if let Some(mut e) = over(
                format!("probe_measurements/{key}"),
                metric,
                measured,
                factor,
            ) {
                e.workload = parameter.parse().ok();
                out.push(e);
            }
        }
    }
    out
}

/// Capacity or resource scenarios: per workload the largest value any
/// launch measured against the budget, and whether the lens stopped it.
fn probes(artifact: &Value, section: &str, manifest: &Value) -> Vec<FactorFailure> {
    let mut out = Vec::new();
    for (scenario, row) in scenarios(artifact, "scenario") {
        let budget = &manifest[section][scenario];
        let Some(factor) = factor_of(manifest, budget) else {
            continue;
        };
        let (pointer, limit, scale, unit) = if section == "capacity_budgets" {
            (
                "/elapsed_ns",
                // The budget in the metric's unit (ns); shown in ms.
                row["threshold_ms"]
                    .as_f64()
                    .or(budget["threshold_ms"].as_f64())
                    .map(|ms| ms * 1e6),
                1e6,
                "ms",
            )
        } else {
            (
                budget["metric"].as_str().unwrap_or("/elapsed_ns"),
                budget["max"].as_f64(),
                if budget["unit"] == "ns" { 1e6 } else { 1.0 },
                match budget["unit"].as_str() {
                    Some("ns") => "ms",
                    other => other.unwrap_or(""),
                },
            )
        };
        let Some(limit) = limit.filter(|l| *l > 0.0) else {
            continue;
        };
        out.extend(scenario_entries(
            row,
            scenario,
            section,
            (pointer, limit, scale, unit),
            factor,
        ));
    }
    out
}

fn scenario_entries(
    row: &Value,
    scenario: &str,
    section: &str,
    (pointer, limit, scale, unit): (&str, f64, f64, &str),
    factor: f64,
) -> Vec<FactorFailure> {
    let worst = worst_per_workload(&raw_events(row), pointer);
    worst
        .into_iter()
        .filter(|(_, (value, _, _))| *value >= factor * limit)
        .map(|(workload, (value, stopped, timed_out))| {
            let metric = if timed_out {
                "elapsed until the time limit (a lower bound)"
            } else {
                pointer.trim_start_matches('/')
            };
            let mut e = entry(
                format!("{section}/{scenario}"),
                metric,
                (value / scale, limit / scale, unit),
                factor,
            );
            e.workload = Some(workload as f64);
            e.stopped = stopped;
            e.timed_out = timed_out;
            e.not_attempted =
                (stopped || timed_out).then(|| format!("every workload above {workload}"));
            e
        })
        .collect()
}

/// One event's workload and value at `pointer`, whether it is the deciding
/// repetition of a stopped launch, and whether it is a step its time limit
/// ended (a lower bound); none for any other failed step.
fn reading(event: &Value, pointer: &str) -> Option<(u64, f64, bool, bool)> {
    let workload = event["workload_value"].as_u64()?;
    let value = event.pointer(pointer).and_then(Value::as_f64)?;
    let ok = event["status"] == "ok";
    let timed_out = !ok && event["note"] == "timeout";
    if !ok && !timed_out {
        return None;
    }
    let stopped = ok
        && event
            .get("launch_stopped")
            .is_some_and(|stop| stop["workload_value"].as_u64() == Some(workload));
    Some((workload, value, stopped, timed_out))
}

/// Per workload the largest finished value (`ok` repetitions, the deciding
/// one of a stopped launch among them), or, with none, how long a step ran
/// before its time limit ended it (a lower bound): value, stopped, timed out.
fn worst_per_workload(events: &[&Value], pointer: &str) -> BTreeMap<u64, (f64, bool, bool)> {
    let mut worst: BTreeMap<u64, (f64, bool, bool)> = BTreeMap::new();
    for (workload, value, stopped, timed_out) in events.iter().filter_map(|e| reading(e, pointer)) {
        let slot = worst.entry(workload).or_insert((value, stopped, timed_out));
        let finished_beats_bound = slot.2 && !timed_out;
        if finished_beats_bound || (slot.2 == timed_out && value > slot.0) {
            *slot = (value, stopped || slot.1, timed_out);
        }
    }
    worst
}

/// The highlight as the top section of an outcomes document.
pub(crate) fn markdown(highlight: &FactorFailures) -> String {
    let mut text = String::from("## Failing by the declared factor\n\n");
    text.push_str(&summary_line(highlight));
    text.push('\n');
    if highlight.entries.is_empty() {
        return text + "\n";
    }
    text.push_str("\n| Promise | Gate | Workload | Measured | Budget | Multiple | Launch stopped | Not attempted |\n|---|---|---|---|---|---|---|---|\n");
    for e in &highlight.entries {
        text.push_str(&format!(
            "| {} | `{}` | {} | {:.3} {} ({}) | {:.3} {} | **{:.1}x** | {} | {} |\n",
            if e.promises.is_empty() {
                "-".into()
            } else {
                e.promises.join(", ")
            },
            e.gate,
            e.workload
                .map_or_else(|| "-".into(), crate::fast::observe::workload_text),
            e.value,
            e.unit,
            e.metric,
            e.budget,
            e.unit,
            e.multiple,
            if e.stopped {
                "yes"
            } else if e.timed_out {
                "timed out"
            } else {
                "no"
            },
            e.not_attempted.as_deref().unwrap_or("-")
        ));
    }
    text + "\n"
}

/// One line: how many gates fail by the factor, or that none do, or that
/// the project declares none.
pub(crate) fn summary_line(highlight: &FactorFailures) -> String {
    let factor = highlight
        .factor
        .map_or_else(|| "its per-budget factors".into(), |f| format!("{f}x"));
    match (highlight.declared, highlight.entries.len()) {
        (false, _) => {
            "The project declares no decided-failure factor: nothing is highlighted.".into()
        }
        (true, 0) => format!("No gate failed by the declared factor ({factor}) or more."),
        (true, n) => {
            format!("{n} measurement(s) failed by the declared factor ({factor}) or more.")
        }
    }
}

/// The terminal block at the end of a run.
pub(crate) fn text(highlight: &FactorFailures) -> String {
    let mut text = format!("{}\n", summary_line(highlight));
    for e in &highlight.entries {
        text.push_str(&format!(
            "  !! {:.1}x  {} {} {:.3} {} against {:.3} {}{}\n",
            e.multiple,
            e.gate,
            e.workload.map_or_else(String::new, |w| format!(
                "at {}",
                crate::fast::observe::workload_text(w)
            )),
            e.value,
            e.unit,
            e.budget,
            e.unit,
            match (e.stopped, e.timed_out) {
                (true, _) => " (launch stopped; larger workloads not attempted)",
                (_, true) => " (timed out: a lower bound; larger workloads not attempted)",
                _ => "",
            }
        ));
    }
    text
}

/// The promises resting on each case of the project's inventory.
pub(crate) fn promises_of(root: &std::path::Path) -> BTreeMap<String, BTreeSet<String>> {
    let read = |path: &str| std::fs::read(root.join(path)).ok();
    let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    if let Ok(inventory) = crate::store::inventory::read("read_at_run_start", &read) {
        for link in inventory.promises {
            map.entry(link.case_id).or_default().insert(link.promise);
        }
    }
    map
}

/// The artifacts a highlight reads.
pub(crate) const ARTIFACTS: [&str; 5] = [
    "slowspots.json",
    "frame_metrics.json",
    "search_workflow_metrics.json",
    "capacity_report.json",
    "resource_profiles.json",
];

/// The highlight of the artifacts in `directory`.
pub(crate) fn of_directory(directory: &std::path::Path, root: &std::path::Path) -> FactorFailures {
    of_artifacts(directory, root, &ARTIFACTS)
}

/// The highlight of the artifacts `names` in `directory`.
pub(crate) fn of_artifacts(
    directory: &std::path::Path,
    root: &std::path::Path,
    names: &[&str],
) -> FactorFailures {
    let manifest = crate::outcomes::load(root).unwrap_or_default();
    let artifacts: Vec<(String, Value)> = names
        .iter()
        .filter_map(|name| {
            let bytes = std::fs::read(directory.join(name)).ok()?;
            Some(((*name).to_owned(), serde_json::from_slice(&bytes).ok()?))
        })
        .collect();
    find(&artifacts, &manifest, &promises_of(root))
}

#[cfg(test)]
mod tests {
    use super::{find, markdown};
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn gates_at_the_factor_or_more_are_highlighted_stopped_or_not() {
        let manifest = json!({"decided_failure_factor": 10,
            "capacity_budgets": {"many": {"threshold_ms": 180}},
            "resource_budgets": {"lazy": {"metric": "/elapsed_ns", "max": 180e6, "unit": "ns"}}});
        let capacity = json!({"scenarios": [{"scenario": "many", "threshold_ms": 180.0, "samples": [
            {"workload_value": 1024, "raw_repetitions": [{"workload_value": 1024, "elapsed_ns": 10e6, "status": "ok"}]},
            {"workload_value": 2048, "raw_repetitions": [{"workload_value": 2048, "elapsed_ns": 49.4e9, "status": "ok",
                "launch_stopped": {"workload_value": 2048, "value": 49.4e9}}]}]}]});
        let resources = json!({"scenarios": [{"scenario": "lazy", "samples": [
            {"workload_value": 10, "elapsed_ns": 180e9, "status": "error", "note": "timeout"}]}]});
        let slow = json!([{"name": "paste/1", "mean_ns": 2.0e9, "threshold_ms": 150.0},
            {"name": "fine/1", "mean_ns": 1.0e6, "threshold_ms": 150.0},
            {"name": "equal/1", "mean_ns": 1.5e9, "threshold_ms": 150.0}]);
        let artifacts = vec![
            ("capacity_report.json".to_owned(), capacity),
            ("slowspots.json".to_owned(), slow),
            ("resource_profiles.json".to_owned(), resources),
        ];
        let promises = BTreeMap::from([(
            "capacity_budgets/many".to_owned(),
            ["many_files".to_owned()].into(),
        )]);
        let found = find(&artifacts, &manifest, &promises);
        let gates: Vec<(&str, bool)> = found
            .entries
            .iter()
            .map(|e| (e.gate.as_str(), e.stopped))
            .collect();
        assert_eq!(
            gates,
            [
                ("resource_budgets/lazy", false),
                ("capacity_budgets/many", true),
                ("criterion/paste/1", false),
                ("criterion/equal/1", false)
            ]
        );
        let timeout = &found.entries[0];
        assert!(
            timeout.timed_out && timeout.metric.contains("lower bound"),
            "{timeout:?}"
        );
        assert_eq!((timeout.value, timeout.unit.as_str()), (180_000.0, "ms"));
        assert!((found.entries[1].multiple - 274.44).abs() < 0.01);
        assert_eq!(found.entries[1].promises, ["many_files"]);
        assert_eq!(
            found.entries[1].not_attempted.as_deref(),
            Some("every workload above 2048")
        );
        let text = markdown(&found);
        assert!(text.contains("**274.4x**"), "{text}");
        // No factor declared: nothing, and the outputs say so.
        let none = find(&artifacts, &json!({}), &promises);
        assert!(none.entries.is_empty());
        assert!(markdown(&none).contains("declares no decided-failure factor"));
        // Declared, nothing that bad: one line saying so.
        let fine = find(&[], &manifest, &promises);
        assert!(markdown(&fine).contains("No gate failed by the declared factor (10x)"));
    }

    #[test]
    fn the_store_lists_failures_by_the_factor_across_runs() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(&dir.path().join("perf.db")).unwrap();
        let host = crate::store::host::Host::current();
        crate::store::tests::insert_run(&store, "r", "running", &host).unwrap();
        let manifest = json!({"decided_failure_factor": 10});
        let slow = json!([{"name": "paste/1", "mean_ns": 2.0e9, "threshold_ms": 150.0}]);
        let found = find(
            &[("slowspots.json".to_owned(), slow)],
            &manifest,
            &BTreeMap::new(),
        );
        store
            .transaction(|store| super::store(store, "r", &found))
            .unwrap();
        let rows = crate::frames::testing::texts(
            &store,
            "SELECT gate || ' ' || round(multiple, 1) || ' ' || stopped FROM factor_failures",
        );
        assert_eq!(rows, ["criterion/paste/1 13.3 0"]);
    }

    /// The highlight of a stored run's artifacts with a factor applied:
    /// `SPLENS_HIGHLIGHT_STORE` (a store), `SPLENS_HIGHLIGHT_RUN`,
    /// `SPLENS_HIGHLIGHT_ROOT` (its project, for the manifest and the
    /// promises), `SPLENS_HIGHLIGHT_FACTOR`; prints the section.
    #[test]
    #[ignore = "reads a stored run named by the environment"]
    fn stored_run_highlight() {
        let var = |name: &str| std::env::var(name).unwrap();
        let store = crate::store::Store::open_existing(std::path::Path::new(&var(
            "SPLENS_HIGHLIGHT_STORE",
        )))
        .unwrap();
        let root = std::path::PathBuf::from(var("SPLENS_HIGHLIGHT_ROOT"));
        let mut manifest = crate::outcomes::load(&root).unwrap();
        manifest["decided_failure_factor"] =
            json!(var("SPLENS_HIGHLIGHT_FACTOR").parse::<f64>().unwrap());
        let artifacts: Vec<(String, serde_json::Value)> = super::ARTIFACTS
            .iter()
            .filter_map(|name| {
                let json =
                    crate::fast::history::artifact(&store, &var("SPLENS_HIGHLIGHT_RUN"), name)
                        .ok()??;
                Some(((*name).to_owned(), json))
            })
            .collect();
        let found = find(&artifacts, &manifest, &super::promises_of(&root));
        println!("{}", markdown(&found));
    }
}

/// `document` with the highlight's section before its first `## ` section
/// (after its title and introduction), or at its end without one.
pub(crate) fn placed(document: &str, highlight: &FactorFailures) -> String {
    let section = markdown(highlight);
    match document.find("\n## ") {
        Some(at) => format!("{}\n{section}{}", &document[..=at], &document[at + 1..]),
        None => format!("{document}\n{section}"),
    }
}

#[derive(serde::Serialize)]
struct Row<'a> {
    run_id: &'a str,
    ordinal: i64,
    gate: &'a str,
    promises: String,
    workload: Option<f64>,
    metric: &'a str,
    value: f64,
    budget: f64,
    unit: &'a str,
    multiple: f64,
    factor: f64,
    stopped: bool,
    timed_out: bool,
    not_attempted: Option<&'a str>,
}

/// The highlight's rows in the run store (schema step 6); in the caller's
/// transaction.
pub(crate) fn store(
    store: &crate::store::Store,
    run_id: &str,
    highlight: &FactorFailures,
) -> anyhow::Result<()> {
    for (ordinal, e) in highlight.entries.iter().enumerate() {
        let row = Row {
            run_id,
            ordinal: ordinal as i64,
            gate: &e.gate,
            promises: e.promises.join(","),
            workload: e.workload,
            metric: &e.metric,
            value: e.value,
            budget: e.budget,
            unit: &e.unit,
            multiple: e.multiple,
            factor: e.factor,
            stopped: e.stopped,
            timed_out: e.timed_out,
            not_attempted: e.not_attempted.as_deref(),
        };
        crate::store::rows::insert(
            store,
            "factor_failure",
            &row,
            crate::store::rows::Conflict::Fail,
        )?;
    }
    Ok(())
}
