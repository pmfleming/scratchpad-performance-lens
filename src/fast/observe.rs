//! One observation per coordinate (case, workload, metric), read from an
//! artifact a producer wrote: the same code reads a fast pass's artifacts
//! and the stored artifacts of earlier runs, so both sides of a comparison
//! are computed alike.
//!
//! What one observation is, per kind:
//! - Criterion: the case's mean (`mean_ns`).
//! - Capacity: per workload, the median of the first launch's repetitions.
//! - Resources: per workload, the first launch's value at the budget's
//!   metric pointer (the median when a launch reports several).
//! - Search workflows: the first trial per endpoint (`first_trial_ms`),
//!   never a median over thirty.
//! - Frame probes: the mean frame time (`mean_ms`).
//!
//! Every case also has a `status` coordinate: its failure signature, if it
//! failed (the kind of failure, the last workload it completed and the one
//! it stalled in).
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The floor a coordinate's band starts from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Criterion,
    Probe,
    Development,
    Pair,
}

impl Kind {
    pub(crate) fn floor(self, floors: &super::band::Floors) -> f64 {
        match self {
            Self::Probe => floors.probe,
            _ => floors.criterion,
        }
    }
}

/// How a case failed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Failure {
    /// `error`, `timeout`, `stopped` (a decided failure), `invalid` or
    /// `invariant` (a correctness predicate).
    pub(crate) kind: String,
    pub(crate) last_completed: Option<f64>,
    pub(crate) stalled: Option<f64>,
    pub(crate) detail: String,
}

impl Failure {
    /// A failure of `kind` not tied to a workload.
    pub(crate) fn of(kind: &str, detail: String) -> Self {
        Self {
            kind: kind.into(),
            last_completed: None,
            stalled: None,
            detail,
        }
    }

    /// The same failure: same kind, same last completed and stalled step.
    pub(crate) fn same(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.last_completed == other.last_completed
            && self.stalled == other.stalled
    }

    pub(crate) fn describe(&self) -> String {
        let at = |label: &str, value: Option<f64>| {
            value.map_or(String::new(), |v| format!(", {label} {}", workload_text(v)))
        };
        format!(
            "{}{}{}",
            self.kind,
            at("last completed", self.last_completed),
            at("stalled at", self.stalled)
        )
    }
}

/// One coordinate as one launch (or pair) measured it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Observation {
    pub(crate) case_id: String,
    pub(crate) workload: Option<f64>,
    pub(crate) metric: String,
    pub(crate) value: Option<f64>,
    /// The budget in the metric's unit, when the case has one.
    pub(crate) limit: Option<f64>,
    /// The budget category (`within`/`over`, or the row's own verdict).
    pub(crate) category: Option<String>,
    pub(crate) failure: Option<Failure>,
    pub(crate) protocol: String,
    pub(crate) kind: Kind,
}

impl Observation {
    pub(crate) fn coordinate(&self) -> String {
        coordinate(&self.case_id, self.workload, &self.metric)
    }

    fn status(case_id: &str, kind: Kind, protocol: &str, failure: Option<Failure>) -> Self {
        Self {
            case_id: case_id.to_owned(),
            workload: None,
            metric: STATUS.into(),
            value: None,
            limit: None,
            category: None,
            failure,
            protocol: protocol.to_owned(),
            kind,
        }
    }
}

/// The metric of a case's status coordinate.
pub(crate) const STATUS: &str = "status";

pub(crate) fn coordinate(case_id: &str, workload: Option<f64>, metric: &str) -> String {
    format!(
        "{case_id}|{}|{metric}",
        workload.map(workload_text).unwrap_or_default()
    )
}

/// A workload as text: whole numbers without a fraction.
pub(crate) fn workload_text(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// How a run's Criterion cases were measured: the protocol of each.
pub(crate) type CriterionProtocol<'a> = &'a dyn Fn(&str) -> String;

/// The protocol of Criterion cases of a normal run (each suite's windows).
pub(crate) const CRITERION_SUITE: &str = "criterion:suite-windows:mean";
/// The protocol of a Criterion case that used the requested 1 s + 2 s.
pub(crate) const CRITERION_SHORT: &str = "criterion:1s+2s:mean";
pub(crate) const PROBE_FIRST_LAUNCH: &str = "probe:first-launch";
pub(crate) const WORKFLOW_FIRST_TRIAL: &str = "workflow:first-trial";
pub(crate) const FRAME_PROBE: &str = "frame-probe:mean";

/// Every observation artifact `name` holds; `manifest` gives resource
/// budgets their metric and limit.
pub(crate) fn artifact(
    name: &str,
    artifact: &Value,
    manifest: &Value,
    criterion: CriterionProtocol<'_>,
) -> Vec<Observation> {
    match name {
        "slowspots.json" | "search_speed.json" => criterion_rows(artifact, criterion),
        "capacity_report.json" => probe_rows(artifact, &|_| Some(capacity_rule(artifact))),
        "resource_profiles.json" => probe_rows(artifact, &|scenario| {
            resource_rule(&manifest["resource_budgets"][scenario])
        }),
        "search_workflow_metrics.json" => workflow_rows(artifact),
        "frame_metrics.json" => frame_rows(artifact),
        _ => Vec::new(),
    }
}

fn criterion_rows(rows: &Value, protocol: CriterionProtocol<'_>) -> Vec<Observation> {
    let mut out = Vec::new();
    for row in rows.as_array().into_iter().flatten() {
        let Some(name) = row["name"].as_str() else {
            continue;
        };
        let case_id = format!("criterion/{name}");
        let protocol = protocol(name);
        let limit = row["threshold_ms"].as_f64().map(|ms| ms * 1e6);
        out.push(Observation {
            case_id: case_id.clone(),
            workload: None,
            metric: "mean_ns".into(),
            value: row["mean_ns"].as_f64().filter(|v| v.is_finite()),
            limit,
            category: limit.and(row["budget_status"].as_str().map(str::to_owned)),
            failure: None,
            protocol: protocol.clone(),
            kind: Kind::Criterion,
        });
        let invalid = row["measurement_status"]
            .as_str()
            .filter(|status| *status != "valid")
            .map(|status| Failure::of("invalid", format!("measurement {status}")));
        out.push(Observation::status(
            &case_id,
            Kind::Criterion,
            &protocol,
            invalid,
        ));
    }
    out
}

/// An artifact's `scenarios` rows with the id each names under `key`.
pub(crate) fn scenarios<'a>(
    artifact: &'a Value,
    key: &'a str,
) -> impl Iterator<Item = (&'a str, &'a Value)> {
    artifact["scenarios"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(move |row| Some((row[key].as_str()?, row)))
}

/// A probe budget: the metric's pointer, its name and its limit.
#[derive(Clone, Debug, PartialEq)]
struct Rule {
    pointer: String,
    metric: String,
    limit: Option<f64>,
}

fn capacity_rule(_: &Value) -> Rule {
    Rule {
        pointer: "/elapsed_ns".into(),
        metric: "elapsed_ms".into(),
        limit: None,
    }
}

fn resource_rule(budget: &Value) -> Option<Rule> {
    let pointer = budget["metric"]
        .as_str()
        .unwrap_or("/elapsed_ns")
        .to_owned();
    let metric = pointer.rsplit('/').next().unwrap_or("value").to_owned();
    Some(Rule {
        pointer,
        metric,
        limit: budget["max"].as_f64(),
    })
}

/// Capacity and resource scenarios: one coordinate per workload of the
/// first launch, and the scenario's status.
fn probe_rows(artifact: &Value, rule: &dyn Fn(&str) -> Option<Rule>) -> Vec<Observation> {
    let mut out = Vec::new();
    for (scenario, row) in scenarios(artifact, "scenario") {
        let Some(mut rule) = rule(scenario) else {
            continue;
        };
        let capacity = rule.metric == "elapsed_ms";
        if capacity {
            rule.limit = row["threshold_ms"].as_f64();
        }
        let kind = if capacity {
            "capacity_budgets"
        } else {
            "resource_budgets"
        };
        let case_id = format!("{kind}/{scenario}");
        let events = first_launch(&raw_events(row));
        out.extend(workloads(&case_id, &events, &rule, capacity));
        out.push(Observation::status(
            &case_id,
            Kind::Probe,
            PROBE_FIRST_LAUNCH,
            failure(&events, row),
        ));
    }
    out
}

/// Every raw event of a scenario row: a capacity row's repetitions, a
/// resource row's samples.
pub(crate) fn raw_events(row: &Value) -> Vec<&Value> {
    let mut events = Vec::new();
    for sample in row["samples"].as_array().into_iter().flatten() {
        match sample["raw_repetitions"].as_array() {
            Some(raw) if !raw.is_empty() => events.extend(raw.iter()),
            _ => events.push(sample),
        }
    }
    events
}

/// The events of the first launch (the lowest `launch_index`; events
/// without one count as launch 0).
fn first_launch<'a>(events: &[&'a Value]) -> Vec<&'a Value> {
    let launch = |event: &Value| event["launch_index"].as_u64().unwrap_or(0);
    let first = events.iter().map(|e| launch(e)).min().unwrap_or(0);
    events
        .iter()
        .filter(|event| launch(event) == first)
        .copied()
        .collect()
}

fn workloads(case_id: &str, events: &[&Value], rule: &Rule, capacity: bool) -> Vec<Observation> {
    let mut by_workload: BTreeMap<u64, Vec<f64>> = BTreeMap::new();
    for event in events.iter().filter(|event| event["status"] == "ok") {
        let (Some(workload), Some(value)) = (
            event["workload_value"].as_u64(),
            event.pointer(&rule.pointer).and_then(Value::as_f64),
        ) else {
            continue;
        };
        let value = if capacity { value / 1e6 } else { value };
        by_workload.entry(workload).or_default().push(value);
    }
    by_workload
        .into_iter()
        .map(|(workload, values)| {
            let value = super::band::median(&values);
            Observation {
                case_id: case_id.to_owned(),
                workload: Some(workload as f64),
                metric: rule.metric.clone(),
                value: Some(value),
                limit: rule.limit,
                category: rule.limit.map(|limit| over(value, limit)),
                failure: None,
                protocol: PROBE_FIRST_LAUNCH.into(),
                kind: Kind::Probe,
            }
        })
        .collect()
}

fn over(value: f64, limit: f64) -> String {
    if value > limit { "over" } else { "within" }.into()
}

/// A scenario's failure in its first launch: a stop, a timeout or an error,
/// with the last workload it completed and the one it stalled in.
fn failure(events: &[&Value], row: &Value) -> Option<Failure> {
    let stopped = events.iter().find_map(|e| e.get("launch_stopped"));
    let bad: Vec<&&Value> = events.iter().filter(|e| e["status"] != "ok").collect();
    if stopped.is_none() && bad.is_empty() && row["status"] != "error" {
        return None;
    }
    let workload = |event: &Value| event["workload_value"].as_f64();
    let last_completed = events
        .iter()
        .filter(|e| e["status"] == "ok")
        .filter_map(|e| workload(e))
        .fold(None, |max: Option<f64>, w| {
            Some(max.map_or(w, |m| m.max(w)))
        });
    let stalled = match stopped {
        Some(stop) => stop["workload_value"].as_f64(),
        None => bad.iter().filter_map(|e| workload(e)).reduce(f64::min),
    };
    let timeout = bad.iter().any(|e| e["note"] == "timeout");
    let kind = match (stopped.is_some(), timeout) {
        (true, _) => "stopped",
        (_, true) => "timeout",
        _ => "error",
    };
    Some(Failure {
        kind: kind.into(),
        last_completed,
        stalled,
        detail: bad
            .first()
            .and_then(|e| e["note"].as_str())
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect(),
    })
}

/// A probe measurement row's id `KEY` or `KEY/PARAMETER`: its case and
/// workload.
fn probe_case(id: &str) -> (String, Option<f64>) {
    let (key, parameter) = id.split_once('/').unwrap_or((id, ""));
    (
        format!("probe_measurements/{key}"),
        parameter.parse::<f64>().ok(),
    )
}

/// A probe measurement row: its value coordinate (from `value` and
/// `category`) and its status, under `protocol`.
struct ProbeRow<'a> {
    id: &'a str,
    metric: &'a str,
    value: Option<f64>,
    limit: Option<f64>,
    category: Option<String>,
    failure: Option<Failure>,
    protocol: &'a str,
}

impl ProbeRow<'_> {
    fn observations(self) -> [Observation; 2] {
        let (case_id, workload) = probe_case(self.id);
        let status = Observation::status(&case_id, Kind::Probe, self.protocol, self.failure);
        let value = Observation {
            case_id,
            workload,
            metric: self.metric.into(),
            value: self.value,
            limit: self.limit,
            category: self.category,
            failure: None,
            protocol: self.protocol.into(),
            kind: Kind::Probe,
        };
        [value, status]
    }
}

fn workflow_rows(artifact: &Value) -> Vec<Observation> {
    scenarios(artifact, "name")
        .flat_map(|(name, row)| {
            let value = row["sample_elapsed_ms"][0].as_f64().filter(|v| *v > 0.0);
            let limit = row["threshold_ms"].as_f64();
            ProbeRow {
                id: name,
                metric: "first_trial_ms",
                value,
                limit,
                category: value.zip(limit).map(|(v, l)| over(v, l)),
                failure: row_failure(row),
                protocol: WORKFLOW_FIRST_TRIAL,
            }
            .observations()
        })
        .collect()
}

fn row_failure(row: &Value) -> Option<Failure> {
    let status = row["measurement_status"].as_str()?;
    (status != "valid").then(|| Failure::of("invalid", format!("measurement {status}")))
}

fn frame_rows(artifact: &Value) -> Vec<Observation> {
    scenarios(artifact, "scenario_id")
        .flat_map(|(id, row)| {
            let over_budget = match (row["p95_ms"].as_f64(), row["budget_ms"].as_f64()) {
                (Some(p95), Some(budget)) => {
                    Some(p95 > budget || row["p99_ms"].as_f64() > row["p99_budget_ms"].as_f64())
                }
                _ => None,
            };
            ProbeRow {
                id,
                metric: "mean_ms",
                value: row["mean_ms"].as_f64().filter(|v| *v > 0.0),
                limit: row["budget_ms"].as_f64(),
                category: over_budget.map(|over| if over { "over" } else { "within" }.into()),
                failure: (row["outcome_valid"] == false)
                    .then(|| Failure::of("invalid", "outcome not valid".into())),
                protocol: FRAME_PROBE,
            }
            .observations()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{artifact, coordinate, Kind, STATUS};
    use serde_json::json;

    #[test]
    fn criterion_rows_give_the_mean_and_its_budget_category() {
        let rows = json!([{"name": "tab_reorder_latency/1000", "mean_ns": 250000.0, "threshold_ms": 1.0,
            "budget_status": "pass", "measurement_status": "valid"},
            {"name": "x/1", "mean_ns": 5.0, "threshold_ms": null, "measurement_status": "invalid"}]);
        let seen = artifact("slowspots.json", &rows, &json!({}), &|_| "p".into());
        assert_eq!(seen.len(), 4);
        assert_eq!(
            seen[0].coordinate(),
            "criterion/tab_reorder_latency/1000||mean_ns"
        );
        assert_eq!(seen[0].limit, Some(1e6));
        assert_eq!(seen[0].category.as_deref(), Some("pass"));
        assert_eq!(seen[0].kind, Kind::Criterion);
        assert!(seen[1].failure.is_none());
        assert_eq!(seen[2].category, None);
        assert_eq!(seen[3].failure.as_ref().unwrap().kind, "invalid");
    }

    #[test]
    fn probe_scenarios_use_the_first_launch_per_workload_and_name_their_failure() {
        let capacity = json!({"scenarios": [{"scenario": "many", "threshold_ms": 100.0, "samples": [
            {"workload_value": 10, "raw_repetitions": [
                {"workload_value": 10, "elapsed_ns": 30e6, "status": "ok", "launch_index": 0},
                {"workload_value": 10, "elapsed_ns": 10e6, "status": "ok", "launch_index": 0},
                {"workload_value": 10, "elapsed_ns": 20e6, "status": "ok", "launch_index": 0},
                {"workload_value": 10, "elapsed_ns": 900e6, "status": "ok", "launch_index": 1}]},
            {"workload_value": 2048, "raw_repetitions": [
                {"workload_value": 2048, "elapsed_ns": 180e9, "status": "error", "note": "timeout", "launch_index": 0}]}]}]});
        let seen = artifact(
            "capacity_report.json",
            &capacity,
            &json!({}),
            &|_| unreachable!(),
        );
        assert_eq!(seen.len(), 2);
        assert_eq!(
            seen[0].coordinate(),
            coordinate("capacity_budgets/many", Some(10.0), "elapsed_ms")
        );
        assert_eq!(seen[0].value, Some(20.0));
        assert_eq!(seen[0].category.as_deref(), Some("within"));
        assert_eq!(seen[1].metric, STATUS);
        let failure = seen[1].failure.as_ref().unwrap();
        assert_eq!(
            (
                failure.kind.as_str(),
                failure.last_completed,
                failure.stalled
            ),
            ("timeout", Some(10.0), Some(2048.0))
        );
        let resources = json!({"scenarios": [{"scenario": "paste", "samples": [
            {"workload_value": 1, "status": "ok", "phase_elapsed_ns": {"publication_ns": 200.0}, "launch_stopped": {"workload_value": 1}}]}]});
        let manifest = json!({"resource_budgets": {"paste": {"metric": "/phase_elapsed_ns/publication_ns", "max": 100.0}}});
        let seen = artifact(
            "resource_profiles.json",
            &resources,
            &manifest,
            &|_| unreachable!(),
        );
        assert_eq!(seen[0].metric, "publication_ns");
        assert_eq!(seen[0].category.as_deref(), Some("over"));
        assert_eq!(seen[1].failure.as_ref().unwrap().kind, "stopped");
    }

    #[test]
    fn workflows_take_the_first_trial_and_frame_probes_the_mean() {
        let workflows = json!({"scenarios": [{"name": "search_workflow_all_completion/10000",
            "sample_elapsed_ms": [30.0, 10.0, 20.0], "threshold_ms": 25.0, "measurement_status": "valid"}]});
        let seen = artifact(
            "search_workflow_metrics.json",
            &workflows,
            &json!({}),
            &|_| unreachable!(),
        );
        assert_eq!(
            seen[0].case_id,
            "probe_measurements/search_workflow_all_completion"
        );
        assert_eq!(
            (seen[0].workload, seen[0].value),
            (Some(10000.0), Some(30.0))
        );
        assert_eq!(seen[0].category.as_deref(), Some("over"));
        let frames = json!({"scenarios": [{"scenario_id": "editor_scroll_frame_120hz/1048576", "mean_ms": 0.13,
            "p95_ms": 0.5, "p99_ms": 0.5, "budget_ms": 8.33, "p99_budget_ms": 12.0}]});
        let seen = artifact(
            "frame_metrics.json",
            &frames,
            &json!({}),
            &|_| unreachable!(),
        );
        assert_eq!(seen[0].value, Some(0.13));
        assert_eq!(seen[0].category.as_deref(), Some("within"));
    }
}
