//! Selection resolved against a small project: unions and intersections,
//! what runs together, controls, the derived kind, and usage errors.
use super::resolve;
use crate::artifacts::selection_plan::{CaseDisposition, RunKind, SelectionPlan, SelectionRequest};
use crate::cli::MeasureOptions;
use crate::config::LensConfig;
use serde_json::{json, Value};

fn outcome(promise: &str) -> Value {
    json!({"promise": promise, "user_outcome": "done", "endpoint": "done", "blocking": "foreground_interaction",
        "residency": "not_applicable", "durability_at_endpoint": "not_required", "workload": "fixture"})
}

/// A project with Many Tabs' cases, a session fixture group that also holds
/// a Session Persistence case, two search workflow keys and a control.
pub(super) fn project(control: bool) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("benches")).unwrap();
    let mut capacity =
        json!({"tab_count_ceiling": {"threshold_ms": 16, "outcome": outcome("many_tabs")}});
    if control {
        capacity["tab_count_ceiling"]["control"] = json!(true);
    }
    let resources: serde_json::Map<String, Value> = [
        "tab_count_resource_tracking",
        "session_persist_cost",
        "large_dirty_buffer_save",
    ]
    .into_iter()
    .map(|id| (id.to_owned(), json!({"metric": "/elapsed_ns", "max": 5, "unit": "ns", "outcome": outcome("many_tabs"), "tags": ["storage"]})))
    .collect();
    let manifest = json!({
        "suites": {"promise_latency": {"tab_reorder_latency": [1000, 10000], "session_persist_latency": [10000]}},
        "probes": {"capacity_probe": ["tab_count_ceiling"],
                   "resource_probe": ["tab_count_resource_tracking", "session_persist_cost", "large_dirty_buffer_save"]},
        "probe_fixture_groups": {"resource_probe": [{"id": "session", "scenarios": ["session_persist_cost", "large_dirty_buffer_save"]}]},
        "probe_measurements": {
            "search_workflow_all_dispatch": {"probe": "search_workflow_metrics", "threshold_ms": 50, "outcome": outcome("many_files")},
            "search_workflow_all_completion": {"probe": "search_workflow_metrics", "threshold_ms": 50, "outcome": outcome("many_files")}},
        "capacity_budgets": capacity,
        "resource_budgets": resources,
    });
    let targets = json!({
        "tab_reorder_latency": {"threshold_ms": 5, "workload_family": "tab-management", "tags": ["tabs"]},
        "session_persist_latency": {"threshold_ms": 5, "workload_family": "session-persistence"},
    });
    std::fs::write(
        root.path().join("benches/measurement_manifest.json"),
        manifest.to_string(),
    )
    .unwrap();
    std::fs::write(
        root.path().join("benches/benchmark_targets.json"),
        targets.to_string(),
    )
    .unwrap();
    root
}

fn options(scenarios: &[&str]) -> MeasureOptions {
    MeasureOptions {
        skip_bench: false,
        fail_on_slow: false,
        index_only: false,
        scenarios: scenarios.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn planned(
    root: &std::path::Path,
    tool: &str,
    request: SelectionRequest,
) -> anyhow::Result<SelectionPlan> {
    let config = LensConfig {
        project_name: "fixture".into(),
        project_root: root.into(),
        output_dir: root.join("target/analysis"),
    };
    let scenarios: Vec<&str> = request.scenarios.iter().map(String::as_str).collect();
    resolve(tool, &config, &options(&scenarios), &request).map(|(_, _, selected)| selected.plan)
}

fn chosen(plan: &SelectionPlan, wanted: CaseDisposition) -> Vec<&str> {
    plan.cases
        .iter()
        .filter(|case| case.disposition == wanted)
        .map(|case| case.case_id.as_str())
        .collect()
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn a_promise_selects_its_closure_and_what_runs_with_it() {
    let root = project(false);
    let request = SelectionRequest {
        promises: strings(&["many_tabs"]),
        ..Default::default()
    };
    let plan = planned(root.path(), "promises", request).unwrap();
    assert_eq!(plan.kind, RunKind::Partial);
    assert_eq!(
        chosen(&plan, CaseDisposition::Selected),
        [
            "capacity_budgets/tab_count_ceiling",
            "criterion/tab_reorder_latency/1000",
            "criterion/tab_reorder_latency/10000",
            "resource_budgets/large_dirty_buffer_save",
            "resource_budgets/session_persist_cost",
            "resource_budgets/tab_count_resource_tracking",
        ]
    );
    let group = plan
        .cases
        .iter()
        .find(|case| case.case_id == "resource_budgets/large_dirty_buffer_save")
        .unwrap();
    assert_eq!(group.reason, "fixture group session runs whole, in order");
    let evaluated: Vec<_> = plan
        .promises
        .iter()
        .filter(|p| p.evaluated)
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(evaluated, ["many_tabs"]);
    assert_eq!(
        plan.producers,
        [
            "slowspots",
            "capacity",
            "resources",
            "speed-report",
            "performance-review"
        ]
    );
    assert_eq!(plan.builds.benches, ["promise_latency"]);
    assert_eq!(plan.controls.note, "the project declares no control cases");
}

#[test]
fn flags_of_one_kind_unite_and_kinds_intersect() {
    let root = project(false);
    let both = SelectionRequest {
        promises: strings(&["many_tabs"]),
        tools: strings(&["capacity", "resources"]),
        ..Default::default()
    };
    let plan = planned(root.path(), "promises", both.clone()).unwrap();
    assert_eq!(chosen(&plan, CaseDisposition::Selected).len(), 4);
    // Intersected with a tool, the promise is no longer complete: not evaluated.
    assert!(plan.promises.iter().all(|p| !p.evaluated));
    let tagged = SelectionRequest {
        tags: strings(&["tabs", "storage"]),
        ..Default::default()
    };
    let plan = planned(root.path(), "promises", tagged).unwrap();
    assert_eq!(chosen(&plan, CaseDisposition::Selected).len(), 5);
    let exact = SelectionRequest {
        benches: strings(&["promise_latency"]),
        cases: strings(&["tab_reorder_latency/10000"]),
        ..Default::default()
    };
    let plan = planned(root.path(), "slowspots", exact).unwrap();
    assert_eq!(
        chosen(&plan, CaseDisposition::Selected),
        ["criterion/tab_reorder_latency/10000"]
    );
    assert_eq!((plan.gates_run, plan.gates_total), (0, 2));
}

#[test]
fn a_workflow_key_brings_its_whole_producer_and_a_complete_filter_is_full() {
    let root = project(false);
    let gate = SelectionRequest {
        gates: strings(&["probe_measurements/search_workflow_all_dispatch"]),
        ..Default::default()
    };
    let plan = planned(root.path(), "promises", gate).unwrap();
    assert_eq!(
        chosen(&plan, CaseDisposition::Selected),
        [
            "probe_measurements/search_workflow_all_completion",
            "probe_measurements/search_workflow_all_dispatch",
        ]
    );
    let everything = SelectionRequest {
        tools: strings(&["capacity"]),
        ..Default::default()
    };
    let plan = planned(root.path(), "capacity", everything).unwrap();
    assert_eq!(plan.kind, RunKind::Full);
}

#[test]
fn controls_join_partial_runs_only() {
    let root = project(true);
    let request = SelectionRequest {
        gates: strings(&["criterion/tab_reorder_latency"]),
        ..Default::default()
    };
    let plan = planned(root.path(), "promises", request).unwrap();
    assert_eq!(
        chosen(&plan, CaseDisposition::Control),
        ["capacity_budgets/tab_count_ceiling"]
    );
    assert!(plan.producers.contains(&"capacity".to_owned()));
    assert_eq!(plan.gates_run, 2, "a control's gate runs");
    let full = planned(root.path(), "promises", SelectionRequest::default()).unwrap();
    assert_eq!(full.kind, RunKind::Full);
    assert!(chosen(&full, CaseDisposition::Control).is_empty());
    assert_eq!(full.controls.note, "a full run adds no controls");
}

#[test]
fn a_scenario_run_stays_a_partial_run_of_its_tool() {
    let root = project(false);
    let request = SelectionRequest {
        scenarios: strings(&["tab_count_resource_tracking"]),
        ..Default::default()
    };
    let plan = planned(root.path(), "resources", request).unwrap();
    assert_eq!(plan.kind, RunKind::Partial);
    assert_eq!(
        chosen(&plan, CaseDisposition::Selected),
        ["resource_budgets/tab_count_resource_tracking"]
    );
}

#[test]
fn every_mistake_is_a_usage_error_before_anything_runs() {
    let root = project(false);
    let cases: [(&str, SelectionRequest); 10] = [
        (
            "promises",
            SelectionRequest {
                promises: strings(&["nope"]),
                ..Default::default()
            },
        ),
        (
            "promises",
            SelectionRequest {
                gates: strings(&["capacity_budgets/nope"]),
                ..Default::default()
            },
        ),
        (
            "promises",
            SelectionRequest {
                tags: strings(&["nope"]),
                ..Default::default()
            },
        ),
        (
            "promises",
            SelectionRequest {
                cases: strings(&["tab_reorder_latency/5"]),
                ..Default::default()
            },
        ),
        (
            "promises",
            SelectionRequest {
                benches: strings(&["editor_frames"]),
                ..Default::default()
            },
        ),
        (
            "promises",
            SelectionRequest {
                tools: strings(&["flamegraphs"]),
                ..Default::default()
            },
        ),
        (
            "promises",
            SelectionRequest {
                promises: strings(&["many_tabs", "many_tabs"]),
                ..Default::default()
            },
        ),
        (
            "promises",
            SelectionRequest {
                promises: strings(&["many_tabs"]),
                benches: strings(&["promise_latency"]),
                tools: strings(&["capacity"]),
                ..Default::default()
            },
        ),
        (
            "promises",
            SelectionRequest {
                promises: strings(&["many_tabs"]),
                exclude_gates: strings(&["resource_budgets/large_dirty_buffer_save"]),
                ..Default::default()
            },
        ),
        (
            "resources",
            SelectionRequest {
                scenarios: strings(&["session_persist_cost"]),
                tags: strings(&["storage"]),
                ..Default::default()
            },
        ),
    ];
    for (tool, request) in cases {
        let error = planned(root.path(), tool, request.clone()).unwrap_err();
        assert!(
            error.downcast_ref::<crate::selection::Usage>().is_some(),
            "{request:?}: {error:#}"
        );
    }
}

#[test]
fn the_plan_text_names_every_case_and_its_reason() {
    let root = project(true);
    let request = SelectionRequest {
        promises: strings(&["many_tabs"]),
        ..Default::default()
    };
    let mut plan = planned(root.path(), "promises", request).unwrap();
    plan.digest = "DIGEST".into();
    plan.expected.basis = "no history".into();
    let golden = include_str!("../../../tests/fixtures/plan-many-tabs.txt");
    assert_eq!(crate::selection::text(&plan), golden);
}
