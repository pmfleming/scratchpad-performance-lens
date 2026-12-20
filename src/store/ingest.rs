//! Rows from the artifacts the producers write: one case result per case an
//! artifact reports, every number it reports for that case, the samples
//! behind it, and the review's gate and promise outcomes.
//!
//! The artifact itself is stored whole; a sample row points into it (a JSON
//! pointer) instead of copying its full object.
use serde_json::Value;

/// One case as an artifact reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CaseRows {
    pub(crate) case_id: String,
    /// The inventory case it reports on, when there is one.
    pub(crate) inventory_case: Option<String>,
    pub(crate) measurement_status: Option<String>,
    pub(crate) budget_status: Option<String>,
    pub(crate) sample_count: Option<i64>,
    pub(crate) summaries: Vec<(String, f64, Option<&'static str>)>,
    pub(crate) samples: Vec<SampleRow>,
}

/// One sample behind a case.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SampleRow {
    pub(crate) step: Option<i64>,
    pub(crate) repetition: Option<i64>,
    pub(crate) workload: Option<f64>,
    pub(crate) workload_unit: Option<String>,
    pub(crate) elapsed_ns: Option<f64>,
    pub(crate) iterations: Option<f64>,
    pub(crate) status: Option<String>,
    pub(crate) pointer: String,
}

/// How an artifact lists its cases.
struct Layout {
    file: &'static str,
    /// The array of case objects: the root, or `scenarios`.
    rows: &'static str,
    /// The field naming a case.
    id: &'static str,
    /// The inventory kind its cases map to.
    kind: &'static str,
    samples: Samples,
}

#[derive(Clone, Copy)]
enum Samples {
    None,
    /// `sample_elapsed_ms`, one value per trial.
    ElapsedMs,
    /// `samples[]`, each with its `raw_repetitions[]` when it has them.
    Repetitions,
    /// `frame_count` frames summarised by quantiles: none stored.
    Frames,
}

const LAYOUTS: &[Layout] = &[
    Layout {
        file: "slowspots.json",
        rows: "",
        id: "name",
        kind: "criterion",
        samples: Samples::None,
    },
    Layout {
        file: "search_speed.json",
        rows: "",
        id: "name",
        kind: "criterion",
        samples: Samples::None,
    },
    Layout {
        file: "frame_metrics.json",
        rows: "scenarios",
        id: "scenario_id",
        kind: "probe_measurements",
        samples: Samples::Frames,
    },
    Layout {
        file: "search_workflow_metrics.json",
        rows: "scenarios",
        id: "name",
        kind: "probe_measurements",
        samples: Samples::ElapsedMs,
    },
    Layout {
        file: "capacity_report.json",
        rows: "scenarios",
        id: "scenario",
        kind: "capacity_budgets",
        samples: Samples::Repetitions,
    },
    Layout {
        file: "resource_profiles.json",
        rows: "scenarios",
        id: "scenario",
        kind: "resource_budgets",
        samples: Samples::Repetitions,
    },
];

/// The cases artifact `name` reports; `known` tells which inventory cases
/// exist.
pub(crate) fn cases(name: &str, artifact: &Value, known: &dyn Fn(&str) -> bool) -> Vec<CaseRows> {
    let Some(layout) = LAYOUTS.iter().find(|layout| layout.file == name) else {
        return Vec::new();
    };
    let rows = if layout.rows.is_empty() {
        artifact
    } else {
        &artifact[layout.rows]
    };
    let prefix = if layout.rows.is_empty() {
        String::new()
    } else {
        format!("/{}", layout.rows)
    };
    let mut seen = std::collections::BTreeSet::new();
    rows.as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, row)| {
            let id = row[layout.id].as_str()?.to_owned();
            seen.insert(id.clone())
                .then(|| case(layout, row, id, &format!("{prefix}/{index}"), known))
        })
        .collect()
}

fn case(
    layout: &Layout,
    row: &Value,
    case_id: String,
    pointer: &str,
    known: &dyn Fn(&str) -> bool,
) -> CaseRows {
    let samples = samples(layout.samples, row, pointer);
    let sample_count = match layout.samples {
        Samples::None => None,
        Samples::Frames => row["frame_count"].as_i64(),
        _ => Some(samples.len() as i64),
    };
    CaseRows {
        inventory_case: inventory_case(layout.kind, &case_id).filter(|id| known(id)),
        measurement_status: row["measurement_status"].as_str().map(str::to_owned),
        budget_status: row["budget_status"].as_str().map(str::to_owned),
        sample_count,
        summaries: summaries(row),
        samples,
        case_id,
    }
}

/// The inventory case an artifact's case reports on: a Criterion name is
/// `group/parameter`; a probe measurement row is `key` or `key/parameter`.
fn inventory_case(kind: &str, case_id: &str) -> Option<String> {
    match kind {
        "criterion" => Some(format!("criterion/{case_id}")),
        "probe_measurements" => {
            let key = case_id.split('/').next()?;
            Some(format!("probe_measurements/{key}"))
        }
        kind => Some(format!("{kind}/{case_id}")),
    }
}

/// Every number and flag a case object reports, at its top level and one
/// level down (`mean_confidence_interval_ns.upper_bound`).
fn summaries(row: &Value) -> Vec<(String, f64, Option<&'static str>)> {
    let mut summaries = Vec::new();
    for (name, value) in row.as_object().into_iter().flatten() {
        match value {
            Value::Object(fields) => {
                for (field, inner) in fields {
                    if let Some(number) = number(inner) {
                        summaries.push((format!("{name}.{field}"), number, unit(name)));
                    }
                }
            }
            value => {
                if let Some(number) = number(value) {
                    summaries.push((name.clone(), number, unit(name)));
                }
            }
        }
    }
    summaries
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64().filter(|value| value.is_finite()),
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        _ => None,
    }
}

/// The unit a field's name declares.
fn unit(name: &str) -> Option<&'static str> {
    [
        ("_ns", "ns"),
        ("_ms", "ms"),
        ("_bytes", "bytes"),
        ("_mb_s", "MB/s"),
    ]
    .iter()
    .find(|(suffix, _)| name.ends_with(suffix))
    .map(|(_, unit)| *unit)
}

fn samples(kind: Samples, row: &Value, pointer: &str) -> Vec<SampleRow> {
    match kind {
        Samples::None | Samples::Frames => Vec::new(),
        Samples::ElapsedMs => row["sample_elapsed_ms"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, value)| SampleRow {
                repetition: Some(index as i64),
                elapsed_ns: value.as_f64().map(|ms| ms * 1e6),
                pointer: format!("{pointer}/sample_elapsed_ms/{index}"),
                ..SampleRow::default()
            })
            .collect(),
        Samples::Repetitions => repetitions(row, pointer),
    }
}

fn repetitions(row: &Value, pointer: &str) -> Vec<SampleRow> {
    let mut rows = Vec::new();
    for (index, sample) in row["samples"].as_array().into_iter().flatten().enumerate() {
        let here = format!("{pointer}/samples/{index}");
        match sample["raw_repetitions"].as_array() {
            Some(raw) if !raw.is_empty() => {
                rows.extend(raw.iter().enumerate().map(|(repetition, value)| {
                    sample_row(value, format!("{here}/raw_repetitions/{repetition}"))
                }))
            }
            _ => rows.push(sample_row(sample, here)),
        }
    }
    rows
}

fn sample_row(value: &Value, pointer: String) -> SampleRow {
    SampleRow {
        step: value["step_index"].as_i64(),
        repetition: value["repeat_index"]
            .as_i64()
            .or_else(|| value["launch_index"].as_i64()),
        workload: value["workload_value"].as_f64(),
        workload_unit: value["workload_unit"].as_str().map(str::to_owned),
        elapsed_ns: value["elapsed_ns"]
            .as_f64()
            .or_else(|| value["elapsed_ms"].as_f64().map(|ms| ms * 1e6)),
        iterations: None,
        status: value["status"].as_str().map(str::to_owned),
        pointer,
    }
}

/// Criterion's batches for one case from its `sample.json`: each sample is
/// `iters` iterations taking `times` nanoseconds in all.
pub(crate) fn criterion_samples(sample: &Value, pointer: &str) -> Vec<SampleRow> {
    let iterations = sample["iters"].as_array().into_iter().flatten();
    let times = sample["times"].as_array().into_iter().flatten();
    iterations
        .zip(times)
        .enumerate()
        .map(|(index, (iterations, time))| {
            let iterations = iterations.as_f64();
            SampleRow {
                repetition: Some(index as i64),
                elapsed_ns: iterations
                    .filter(|count| *count > 0.0)
                    .and_then(|count| time.as_f64().map(|total| total / count)),
                iterations,
                pointer: format!("{pointer}#{index}"),
                ..SampleRow::default()
            }
        })
        .collect()
}

/// One gate's verdict as the review computed it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GateRow {
    pub(crate) kind: String,
    pub(crate) gate_id: String,
    pub(crate) verdict: Option<String>,
    pub(crate) observation_status: Option<String>,
    pub(crate) budget: Option<String>,
}

/// One promise's outcome as the review computed it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PromiseRow {
    pub(crate) promise_id: String,
    pub(crate) fields: Value,
}

/// The gate and promise outcomes of `performance_review.json`.
pub(crate) fn outcomes(review: &Value) -> (Vec<GateRow>, Vec<PromiseRow>) {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let gates = review["outcome_matrix"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|gate| {
            Some(GateRow {
                kind: gate["kind"].as_str()?.to_owned(),
                gate_id: gate["id"].as_str()?.to_owned(),
                verdict: text(&gate["verdict"]),
                observation_status: text(&gate["observation_status"]),
                budget: (!gate["budget"].is_null()).then(|| gate["budget"].to_string()),
            })
        })
        .collect();
    let promises = review["scenarios"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|promise| {
            Some(PromiseRow {
                promise_id: promise["id"].as_str()?.to_owned(),
                fields: promise.clone(),
            })
        })
        .collect();
    (gates, promises)
}

#[cfg(test)]
mod tests {
    use super::{cases, criterion_samples, outcomes};
    use serde_json::json;

    #[test]
    fn cases_carry_their_numbers_samples_and_inventory_case() {
        let known = |id: &str| id != "probe_measurements/ui_render_frame_120hz";
        let slow = json!([{"name": "tab_reorder_latency/1000", "mean_ns": 5.0,
            "mean_confidence_interval_ns": {"lower_bound": 4.0, "upper_bound": 6.0},
            "budget_status": "pass", "measurement_status": "valid", "targets": ["a"]}]);
        let rows = cases("slowspots.json", &slow, &known);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].inventory_case.as_deref(),
            Some("criterion/tab_reorder_latency/1000")
        );
        assert_eq!(rows[0].budget_status.as_deref(), Some("pass"));
        assert!(rows[0].summaries.contains(&(
            "mean_confidence_interval_ns.upper_bound".into(),
            6.0,
            Some("ns")
        )));
        let capacity = json!({"scenarios": [{"scenario": "tab_count_ceiling", "samples": [
            {"step_index": 0, "raw_repetitions": [{"step_index": 0, "repeat_index": 0, "elapsed_ns": 10, "status": "ok", "workload_value": 100},
                                                  {"step_index": 0, "repeat_index": 1, "elapsed_ns": 12, "status": "ok", "workload_value": 100}]},
            {"step_index": 1, "elapsed_ms": 2.0, "status": "timeout"}]}]});
        let rows = cases("capacity_report.json", &capacity, &known);
        let samples = &rows[0].samples;
        assert_eq!(rows[0].sample_count, Some(3));
        assert_eq!(
            samples[1].pointer,
            "/scenarios/0/samples/0/raw_repetitions/1"
        );
        assert_eq!(samples[1].elapsed_ns, Some(12.0));
        assert_eq!(samples[2].elapsed_ns, Some(2e6));
        assert_eq!(samples[2].status.as_deref(), Some("timeout"));
        let frames = json!({"scenarios": [{"scenario_id": "ui_render_frame_120hz", "frame_count": 2000, "p99_ms": 0.5, "over_budget": false}]});
        let rows = cases("frame_metrics.json", &frames, &known);
        assert_eq!(rows[0].inventory_case, None, "not a manifest case");
        assert_eq!(rows[0].sample_count, Some(2000));
        assert!(rows[0].samples.is_empty(), "frame times are never stored");
        assert!(rows[0]
            .summaries
            .contains(&("over_budget".into(), 0.0, None)));
        assert!(cases("speed_efficiency_report.json", &frames, &known).is_empty());
    }

    #[test]
    fn criterion_batches_become_per_iteration_samples() {
        let sample = json!({"iters": [2.0, 4.0], "times": [10.0, 40.0]});
        let rows = criterion_samples(&sample, "criterion/a/1/new/sample.json");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].elapsed_ns, Some(10.0));
        assert_eq!(rows[1].iterations, Some(4.0));
        assert_eq!(rows[1].pointer, "criterion/a/1/new/sample.json#1");
    }

    #[test]
    fn the_review_gives_gate_and_promise_outcomes() {
        let review = json!({"outcome_matrix": [{"kind": "capacity_budgets", "id": "x", "verdict": "fail", "budget": {"max": 1}}],
            "scenarios": [{"id": "large_files", "promise_health": "fail", "budget_misses": 1}]});
        let (gates, promises) = outcomes(&review);
        assert_eq!(gates[0].verdict.as_deref(), Some("fail"));
        assert_eq!(gates[0].budget.as_deref(), Some("{\"max\":1}"));
        assert_eq!(promises[0].promise_id, "large_files");
    }
}
