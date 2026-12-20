//! A partial run judged as a full run judges the same evidence: for every
//! nonempty subset of the promises, the inputs a full run read are cut to
//! what a run of that subset would measure, and its review must give each
//! selected promise exactly the review the full evaluation gives it (health,
//! coverage, scale checks, missing ids, evidence), each gate it ran the full
//! verdict, and every other promise `not_evaluated` and gate `not_run`.
use super::resolve;
use crate::artifacts::performance_review::{
    GateOutcome, PerformanceReviewArtifact, PerformanceReviewScenario, PromiseHealth,
};
use crate::artifacts::selection_plan::SelectionRequest;
use crate::cli::MeasureOptions;
use crate::config::LensConfig;
use crate::producers::review::evaluate::{evaluate, ReviewInputs};
use crate::selection::active::ReviewScope;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

/// The review's verdict on every subset of `promises`: the mismatches found.
pub(super) fn replay(root: &Path, full_inputs: &ReviewInputs, promises: &[&str]) -> Vec<String> {
    let none = |_: &mut _, _: bool| Ok(());
    let full = evaluate(full_inputs, None, &none).expect("full evaluation");
    let mut mismatches = Vec::new();
    for mask in 1..(1u32 << promises.len()) {
        let subset: Vec<String> = promises
            .iter()
            .enumerate()
            .filter(|(index, _)| mask & (1 << index) != 0)
            .map(|(_, id)| (*id).to_owned())
            .collect();
        mismatches.extend(one(root, full_inputs, &full, &subset));
    }
    mismatches
}

fn one(
    root: &Path,
    full_inputs: &ReviewInputs,
    full: &PerformanceReviewArtifact,
    subset: &[String],
) -> Vec<String> {
    let config = LensConfig {
        project_name: "replay".into(),
        project_root: root.into(),
        output_dir: root.join("target/analysis"),
    };
    let options = MeasureOptions {
        skip_bench: false,
        fail_on_slow: false,
        index_only: false,
        scenarios: Vec::new(),
    };
    let request = SelectionRequest {
        promises: subset.to_vec(),
        ..Default::default()
    };
    let (_, _, selected) = resolve("promises", &config, &options, &request).expect("selection");
    let measured: BTreeSet<String> = selected
        .resolution
        .measured()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let scope = ReviewScope {
        scope: crate::artifacts::selection_plan::RunScope {
            kind: selected.plan.kind,
            evaluated_promises: selected.resolution.evaluated.iter().cloned().collect(),
            ..Default::default()
        },
        not_run: selected
            .plan
            .gates
            .iter()
            .filter(|gate| !gate.run)
            .map(|gate| gate.id.clone())
            .collect(),
        baseline: None,
    };
    let inputs = cut(full_inputs, &measured, &selected.plan.producers);
    let none = |_: &mut _, _: bool| Ok(());
    let partial = evaluate(&inputs, Some(&scope), &none).expect("partial evaluation");
    let missed = subset
        .iter()
        .filter(|id| !scope.evaluates(id))
        .map(|id| format!("{subset:?}: requested {id} was not evaluated"));
    let mut found: Vec<String> = missed.collect();
    found.extend(compare(subset, full, &partial, &scope));
    found
}

/// The inputs as a run that measured only `measured` would have written
/// them; producers that run whole keep all their rows when they ran.
fn cut(inputs: &ReviewInputs, measured: &BTreeSet<String>, producers: &[String]) -> ReviewInputs {
    let keep_rows = |payload: &Value, prefix: &str, field: &str| -> Value {
        let rows = payload.as_array().cloned().unwrap_or_default();
        Value::Array(
            rows.into_iter()
                .filter(|row| {
                    let id = row[field].as_str().unwrap_or_default();
                    measured.contains(&format!("{prefix}/{id}"))
                })
                .collect(),
        )
    };
    let ran = |tool: &str| producers.iter().any(|p| p == tool);
    let mut cut = inputs.clone();
    cut.slowspots = keep_rows(&inputs.slowspots, "criterion", "name");
    cut.search = keep_rows(&inputs.search, "criterion", "name");
    cut.capacity
        .scenarios
        .retain(|row| measured.contains(&format!("capacity_budgets/{}", row.scenario)));
    cut.resources["scenarios"] = keep_rows(
        &inputs.resources["scenarios"],
        "resource_budgets",
        "scenario",
    );
    if !ran("frame-metrics") {
        cut.frame_metrics = json!({"scenarios": []});
    }
    if !ran("search-workflows") {
        cut.workflows = json!({"scenarios": []});
    }
    cut
}

fn compare(
    subset: &[String],
    full: &PerformanceReviewArtifact,
    partial: &PerformanceReviewArtifact,
    scope: &ReviewScope,
) -> Vec<String> {
    let promises = full
        .scenarios
        .iter()
        .zip(&partial.scenarios)
        .filter_map(|(want, got)| {
            promise(scope, want, got).map(|problem| format!("{subset:?}: {problem}"))
        });
    let gates = full
        .outcome_matrix
        .iter()
        .zip(&partial.outcome_matrix)
        .filter_map(|(want, got)| {
            gate(scope, want, got).map(|problem| format!("{subset:?}: {problem}"))
        });
    promises.chain(gates).collect()
}

/// An evaluated promise's review must equal the full one; any other must
/// be `not_evaluated`.
fn promise(
    scope: &ReviewScope,
    want: &PerformanceReviewScenario,
    got: &PerformanceReviewScenario,
) -> Option<String> {
    if !scope.evaluates(&want.id) {
        return (got.promise_health != PromiseHealth::NotEvaluated)
            .then(|| format!("{} is not not_evaluated", got.id));
    }
    (json!(want) != json!(got)).then(|| format!("{} differs from the full review", want.id))
}

/// A gate the run ran must have the full verdict and observation; any
/// other must be `not_run`.
fn gate(scope: &ReviewScope, want: &GateOutcome, got: &GateOutcome) -> Option<String> {
    let id = format!("{}/{}", want.kind, want.id);
    let ran = !scope.not_run.contains(&id);
    let expected = if ran {
        want.verdict.as_str()
    } else {
        "not_run"
    };
    let differs =
        got.verdict != expected || (ran && got.observation_status != want.observation_status);
    differs.then(|| format!("gate {id} is {} not {expected}", got.verdict))
}

/// Full inputs for the small project of the selection tests: a row for every
/// case, some passing and some failing, latency rows associated by family.
fn synthetic(root: &Path) -> ReviewInputs {
    let manifest: Value = serde_json::from_slice(
        &std::fs::read(root.join("benches/measurement_manifest.json")).unwrap(),
    )
    .unwrap();
    let criterion = |name: &str, family: &str, status: &str| {
        json!({"name": name, "benchmark_key": name.split('/').next(), "workload_family": family,
            "measurement_status": "valid", "budget_status": status, "threshold_ms": 5.0,
            "threshold_authoritative": true, "budget_probe_ns": if status == "pass" {1e6} else {9e6},
            "measurement_scope": "prepared_component", "mean_ns": 1e6,
            "measurement_contract": {"text_backing": "owned", "production_path": true, "code_path": "x"}})
    };
    let resource = |id: &str, status: &str| {
        json!({"scenario": id, "budget_status": status, "samples": [{"status": "ok", "elapsed_ms": 1.0,
            "measurement_scope": "prepared_operation", "peak_live_bytes": 10, "workload_value": 10_000}]})
    };
    ReviewInputs {
        slowspots: json!([
            criterion("tab_reorder_latency/1000", "tab-management", "pass"),
            criterion("tab_reorder_latency/10000", "tab-management", "fail"),
            criterion(
                "session_persist_latency/10000",
                "session-persistence",
                "pass"
            ),
        ]),
        search: json!([]),
        capacity: capacity(),
        resources: json!({"scenarios": [resource("tab_count_resource_tracking", "pass"),
            resource("session_persist_cost", "fail"), resource("large_dirty_buffer_save", "pass")]}),
        flamegraphs: json!([]),
        speed_report: json!({}),
        frame_metrics: json!({"scenarios": []}),
        workflows: json!({"scenarios": [
            {"scenario_id": "search_workflow_all_dispatch", "benchmark_key": "search_workflow_all_dispatch",
             "family": "search", "budget_status": "pass", "measurement_status": "valid"},
            {"scenario_id": "search_workflow_all_completion", "benchmark_key": "search_workflow_all_completion",
             "family": "search", "budget_status": "fail", "measurement_status": "valid"}]}),
        residency: Value::Null,
        manifest,
        source_artifacts: Vec::new(),
        noisy_sources: Vec::new(),
    }
}

#[test]
fn every_subset_of_promises_is_judged_as_the_full_run_judges_it() {
    let root = super::tests::project(false);
    let inputs = synthetic(root.path());
    // Promises with no case in this small project cannot be selected.
    let promises = ["many_tabs", "many_files", "search", "session_restore"];
    let mismatches = replay(root.path(), &inputs, &promises);
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// The same check on a real full run: `SPLENS_REPLAY_ROOT` is a project
/// root holding the run's `benches/` files, `SPLENS_REPLAY_INPUTS` the
/// run's output directory (the imported reference run's, for example).
#[test]
#[ignore = "needs a stored full run: SPLENS_REPLAY_ROOT and SPLENS_REPLAY_INPUTS"]
fn every_subset_of_promises_matches_a_stored_full_run() {
    let root = std::path::PathBuf::from(std::env::var("SPLENS_REPLAY_ROOT").unwrap());
    let inputs = std::path::PathBuf::from(std::env::var("SPLENS_REPLAY_INPUTS").unwrap());
    let read = |name: &str, default: Value| {
        std::fs::read(inputs.join(name))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(default)
    };
    let full = ReviewInputs {
        slowspots: read("slowspots.json", json!([])),
        search: read("search_speed.json", json!([])),
        capacity: serde_json::from_value(read("capacity_report.json", json!({}))).unwrap(),
        resources: read("resource_profiles.json", json!({"scenarios": []})),
        flamegraphs: read("flamegraphs.json", json!([])),
        speed_report: read("speed_efficiency_report.json", json!({})),
        frame_metrics: read("frame_metrics.json", json!({"scenarios": []})),
        workflows: read("search_workflow_metrics.json", json!({"scenarios": []})),
        residency: Value::Null,
        manifest: serde_json::from_slice(
            &std::fs::read(root.join("benches/measurement_manifest.json")).unwrap(),
        )
        .unwrap(),
        source_artifacts: Vec::new(),
        noisy_sources: Vec::new(),
    };
    let promises = crate::producers::review::dependencies::promise_ids();
    let mismatches = replay(&root, &full, &promises);
    eprintln!(
        "{} subsets replayed; {} mismatches",
        (1 << promises.len()) - 1,
        mismatches.len()
    );
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

fn capacity() -> crate::artifacts::capacity_report::CapacityReportArtifact {
    use crate::artifacts::capacity_report::{
        CapacityReportArtifact, CapacitySample, CapacityScenario,
    };
    CapacityReportArtifact {
        scenarios: vec![CapacityScenario {
            scenario: "tab_count_ceiling".into(),
            threshold_ms: 16.0,
            threshold_authoritative: true,
            ceiling_reached: Some(false),
            samples: vec![CapacitySample {
                workload_value: Some(10_000),
                complete: true,
                repetition_count: 3,
                elapsed_ms: Some(4.0),
                status: "ok".into(),
                measurement_scope: Some("prepared_operation".into()),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}
