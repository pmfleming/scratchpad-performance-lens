mod coverage;
pub(crate) mod dependencies;
pub(crate) mod evaluate;
mod evidence;
mod health;
mod inventory;
mod noise;
mod outcomes;
mod registry;
pub fn describe_promises(root: &std::path::Path, output: &std::path::Path) -> Result<()> {
    let manifest = crate::outcomes::load(root)?;
    let rows = outcomes::matrix(&manifest, &[], &[], &[])?;
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(output, outcomes::markdown(&rows))?;
    Ok(())
}

#[cfg(test)]
mod scale_tests;

use super::common::{mean_ms, scenarios_array, valid_frame};
use super::render::render_performance_review;
use crate::artifacts::capacity_report::CapacityScenario;
use crate::artifacts::performance_review::{
    CoverageStatus, MeasurementClassSummary, MeasurementSplit, PerformanceReviewScenario,
    PromiseHealth, ScaleCheckStatus, ScenarioEvidence,
};
use crate::cli::MeasureOptions;
use crate::config::LensConfig;
use crate::shared;
use anyhow::Result;
use evidence::{over_budget_latency, resource_contract_failed, review_row_matches};
use health::{promise_health, scale_checks, scenario_gaps, scenario_opportunities};
pub use inventory::validate as validate_registry;
#[cfg(test)]
use registry::review_scenarios;
use registry::{promised_scale_payload, ReviewScenario};
use serde_json::{json, Value};

/// What each promise rests on, as `(promise, role, kind, key)`; see
/// [`dependencies::references`]. For the run store's inventory.
pub(crate) fn registry_references() -> Vec<(&'static str, String, &'static str, &'static str)> {
    dependencies::references()
}

/// Both coverage and scale dependencies participate in a promise-focused run.
pub(crate) fn required_probe_scenarios(capacity: bool) -> std::collections::BTreeSet<&'static str> {
    dependencies::probe_scenarios(capacity)
}
pub fn performance_review(config: &LensConfig, _options: MeasureOptions) -> Result<()> {
    let (inputs, context) = evaluate::read(config)?;
    let scope = crate::selection::active::review_scope();
    let baseline = scope
        .as_ref()
        .and_then(|scope| scope.baseline.clone())
        .unwrap_or_else(|| crate::baselines::default_path(config));
    let annotate = |scenario: &mut PerformanceReviewScenario, evaluated: bool| {
        crate::baselines::annotate_at(
            &baseline,
            &context,
            std::slice::from_mut(scenario),
            evaluated,
        )
    };
    let mut artifact = evaluate::evaluate(&inputs, scope.as_deref(), &annotate)?;
    artifact.factor_failures =
        crate::highlight::of_directory(&config.output_dir, &config.project_root);
    annotate_drift(&mut artifact.outcome_matrix, &config.output_dir);
    // Failures by the declared factor come first, before the per-promise detail.
    std::fs::write(
        config.output_dir.join("promise-outcomes.md"),
        crate::highlight::placed(
            &outcomes::markdown(&artifact.outcome_matrix),
            &artifact.factor_failures,
        ),
    )?;
    let payload = serde_json::to_value(&artifact)?;
    shared::write_visibility(
        &config.output_dir.join("performance_review.json"),
        &payload,
        "performance review",
        render_performance_review(&payload),
    )
}

/// Each gate carries the hash control drift around the producer that
/// measured it.
fn annotate_drift(
    rows: &mut [crate::artifacts::performance_review::GateOutcome],
    directory: &std::path::Path,
) {
    let drift = crate::quiet::drift(
        directory,
        &[
            "capacity_report.json",
            "resource_profiles.json",
            "frame_metrics.json",
            "search_workflow_metrics.json",
        ],
    );
    for row in rows {
        let artifact = match (row.kind.as_str(), row.budget["probe"].as_str()) {
            ("capacity_budgets", _) => "capacity_report.json",
            ("resource_budgets", _) => "resource_profiles.json",
            (_, Some("search_workflow_metrics")) => "search_workflow_metrics.json",
            _ => "frame_metrics.json",
        };
        row.control_drift = drift.get(artifact).copied();
    }
}

// Only this report needs presentation aliases for raw frame evidence.
fn frame_rows(payload: &Value) -> Vec<Value> {
    scenarios_array(payload)
        .iter()
        .cloned()
        .map(|mut row| {
            let id = row["scenario_id"].as_str().unwrap_or("").to_owned();
            let key = shared::benchmark_key(&id);
            row["name"] = json!(id);
            row["benchmark_key"] = json!(key);
            row["evidence_kind"] = json!("frame");
            row["threshold_ms"] = row["budget_ms"].clone();
            row["threshold_authoritative"] = json!(true);
            row["measurement_status"] = json!(if valid_frame(&row) {
                "valid"
            } else {
                "invalid"
            });
            // Wheel-scroll is not the same family as component scroll benchmarks.
            let (promise, keys) = dependencies::FRAME_PROMISE;
            if keys.contains(&key) {
                row["promise_scenarios"] = json!([promise]);
            }
            row
        })
        .collect()
}

fn build_review_scenario(
    scenario: &ReviewScenario,
    latency: &[Value],
    capacity: &[CapacityScenario],
    resources: &[Value],
    flamegraphs: &[Value],
    capacity_synthetic: bool,
    resources_synthetic: bool,
) -> PerformanceReviewScenario {
    let latency_rows: Vec<_> = latency
        .iter()
        .filter(|row| review_row_matches(row, scenario))
        .cloned()
        .collect();
    let capacity_rows: Vec<_> = capacity
        .iter()
        .filter(|row| scenario.capacity_scenarios.contains(&row.scenario.as_str()))
        .cloned()
        .collect();
    let resource_rows: Vec<_> = resources
        .iter()
        .filter(|row| {
            row["scenario"]
                .as_str()
                .is_some_and(|id| scenario.resource_scenarios.contains(&id))
        })
        .cloned()
        .collect();
    let profile_rows: Vec<_> = flamegraphs
        .iter()
        .filter(|row| {
            row["id"]
                .as_str()
                .is_some_and(|id| scenario.profile_ids.contains(&id))
        })
        .cloned()
        .collect();
    let axes = coverage::axes(
        scenario,
        &latency_rows,
        &capacity_rows,
        &resource_rows,
        &profile_rows,
        capacity_synthetic,
        resources_synthetic,
    );
    let axis_values = [&axes.speed, &axes.capacity, &axes.resource, &axes.profiles];
    let required = axis_values.iter().filter(|axis| axis.required).count();
    let covered = axis_values
        .iter()
        .filter(|axis| axis.required && axis.covered)
        .count();
    let coverage_status = if required == covered {
        CoverageStatus::Covered
    } else if axis_values
        .iter()
        .any(|axis| axis.required && axis.available_count > 0)
    {
        CoverageStatus::Thin
    } else {
        CoverageStatus::Missing
    };
    let mut gaps = scenario_gaps(&axes);
    let uncertain_resources: Vec<_> = resource_rows
        .iter()
        .filter(|row| row["budget_status"] == "uncertain")
        .filter_map(|row| row["scenario"].as_str())
        .collect();
    if !uncertain_resources.is_empty() {
        gaps.push(format!(
            "Complete resource evidence straddles the budget: {}.",
            uncertain_resources.join(", ")
        ));
    }
    let scale_checks = scale_checks(
        scenario,
        &capacity_rows,
        &resource_rows,
        capacity_synthetic,
        resources_synthetic,
    );
    let budget_misses = latency_rows
        .iter()
        .filter(|row| {
            scenario
                .benchmark_keys
                .contains(&row["benchmark_key"].as_str().unwrap_or(""))
                && crate::measurement_contract::eligible(
                    row["benchmark_key"].as_str().unwrap_or(""),
                    &row["measurement_contract"],
                )
                && over_budget_latency(row)
        })
        .count()
        + if resources_synthetic {
            0
        } else {
            resource_rows
                .iter()
                .filter(|row| resource_contract_failed(row))
                .count()
        };
    let ceilings_reached = capacity_rows
        .iter()
        .filter(|row| row.ceiling_reached.unwrap_or(false))
        .count();
    let scale_failures = scale_checks
        .iter()
        .filter(|check| check.status == ScaleCheckStatus::FailedBeforePromise)
        .count();
    let missing_scale_targets = scale_checks.iter().filter(|check| !check.met).count();
    let synthetic_evidence = (capacity_synthetic && !capacity_rows.is_empty())
        || (resources_synthetic && !resource_rows.is_empty());
    let mut promise_health = promise_health(
        coverage_status,
        budget_misses,
        scale_failures,
        missing_scale_targets,
        synthetic_evidence,
    );
    if promise_health == PromiseHealth::Pass && !uncertain_resources.is_empty() {
        promise_health = PromiseHealth::AtRisk;
    }
    let gaps_empty = gaps.is_empty();
    PerformanceReviewScenario {
        id: scenario.id.to_string(),
        title: scenario.title.to_string(),
        promise: scenario.promise.to_string(),
        promise_health,
        baseline_comparison: Default::default(),
        synthetic_evidence,
        coverage_status,
        coverage_score: if required == 0 {
            1.0
        } else {
            (covered as f64 / required as f64 * 1000.0).round() / 1000.0
        },
        axes,
        promised_scale: promised_scale_payload(scenario),
        scale_checks,
        gaps,
        opportunities: if promise_health == PromiseHealth::AtRisk && !uncertain_resources.is_empty()
        {
            vec![
                "Resolve resource measurements that straddle the budget before claiming a pass."
                    .into(),
            ]
        } else {
            scenario_opportunities(promise_health, gaps_empty)
        },
        implementations: Vec::new(),
        implementation_count: 0,
        measurement_split: MeasurementSplit {
            ceiling_health: MeasurementClassSummary {
                label: "Ceiling / Promise Health".to_string(),
                purpose: "Shows whether a seven-promise scale boundary still passes.".to_string(),
                count: capacity_rows.len(),
                ceilings_reached: Some(ceilings_reached),
                budget_misses: None,
                available: None,
            },
            targeted_path: MeasurementClassSummary {
                label: "Targeted Path".to_string(),
                purpose:
                    "Shows whether a specific implementation path or recent change is working."
                        .to_string(),
                count: latency_rows.len() + resource_rows.len(),
                ceilings_reached: None,
                budget_misses: Some(budget_misses),
                available: None,
            },
            diagnostic_profile: MeasurementClassSummary {
                label: "Diagnostic Profile".to_string(),
                purpose:
                    "Explains where time goes after a targeted or ceiling probe finds pressure."
                        .to_string(),
                count: profile_rows.len(),
                ceilings_reached: None,
                budget_misses: None,
                available: Some(
                    profile_rows
                        .iter()
                        .filter(|row| row["available"].as_bool().unwrap_or(false))
                        .count(),
                ),
            },
        },
        budget_misses,
        ceilings_reached,
        scale_failures,
        max_latency_ms: latency_rows
            .iter()
            .filter_map(mean_ms)
            .fold(None, |max: Option<f64>, value| {
                Some(max.map_or(value, |old| old.max(value)))
            }),
        peak_working_set_bytes: capacity_rows
            .iter()
            .filter_map(|row| row.peak_working_set_bytes)
            .chain(resource_rows.iter().filter_map(|row| {
                row["peak_working_set_bytes"]
                    .as_i64()
                    .or_else(|| row["max_working_set_bytes"].as_i64())
            }))
            .max(),
        evidence: ScenarioEvidence {
            latency: latency_rows,
            capacity: capacity_rows
                .into_iter()
                .filter_map(|row| serde_json::to_value(row).ok())
                .collect(),
            resources: resource_rows,
            profiles: profile_rows,
        },
    }
}
#[cfg(test)]
mod tests {
    use super::{build_review_scenario, frame_rows, review_scenarios};
    use crate::artifacts::capacity_report::{CapacitySample, CapacityScenario};
    use crate::artifacts::performance_review::{
        CeilingStatus, CoverageStatus, PromiseHealth, ScaleCheckStatus,
    };
    use crate::shared;
    use serde_json::json;

    #[test]
    fn complete_uncertain_resources_are_covered_without_claiming_a_pass() {
        let definition = super::ReviewScenario {
            id: "fixture",
            title: "Fixture",
            promise: "Fixture",
            families: &[],
            benchmark_keys: &[],
            capacity_scenarios: &[],
            resource_scenarios: &["fixture"],
            profile_ids: &[],
            scale_targets: &[],
        };
        let row = build_review_scenario(
            &definition,
            &[],
            &[],
            &[json!({
                "scenario":"fixture", "budget_status":"uncertain", "samples":[{
                    "status":"ok", "elapsed_ms":1, "measurement_scope":"prepared_operation",
                    "peak_live_bytes":100
                }]
            })],
            &[],
            false,
            false,
        );
        assert_eq!(row.coverage_status, CoverageStatus::Covered);
        assert_eq!(row.promise_health, PromiseHealth::AtRisk);
        assert!(row.gaps.iter().all(|s| !s.contains("Missing")));
        assert!(row.opportunities.iter().all(|s| !s.contains("missing")));
    }

    #[test]
    fn fresh_but_incompatible_capacity_is_not_silently_missing() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let config = crate::config::LensConfig {
            project_name: "fixture".into(),
            project_root: root.path().into(),
            output_dir: root.path().into(),
        };
        let path = root.path().join("capacity_report.json");
        std::fs::write(&path, r#"{"scenarios":[{"scenario":"tab_count_ceiling"}]}"#)?;
        crate::provenance::record(
            &config,
            "capacity_report.json",
            0.0,
            &crate::provenance::context(root.path()),
            true,
        )?;
        let options = crate::cli::MeasureOptions {
            skip_bench: true,
            fail_on_slow: false,
            index_only: false,
            scenarios: Vec::new(),
        };
        let error = super::performance_review(&config, options.clone()).unwrap_err();
        assert!(error
            .to_string()
            .contains("capacity_report.json has an incompatible capacity schema"));
        assert!(!root.path().join("performance_review.json").exists());
        std::fs::remove_file(path)?;
        assert!(super::performance_review(&config, options)
            .unwrap_err()
            .to_string()
            .contains("missing project measurement manifest"));
        Ok(())
    }

    #[test]
    fn either_frame_tail_budget_changes_promise_health_and_keeps_scope() {
        let scenario = review_scenarios()
            .into_iter()
            .find(|s| s.id == "large_files")
            .unwrap();
        for (p95, p99, missed) in [(7.0, 10.0, false), (9.0, 10.0, true), (7.0, 20.0, true)] {
            let payload = json!({"scenarios":[{"scenario_id":"editor_scroll_event_to_tessellation/67108864",
                "measurement_contract":{"fixture_kind":"non_repeating","fixture_revision":2,"text_backing":"store","production_path":true,"code_path":"app","document_bytes":67108864},
                "measurement_scope":"end_to_end_event_to_tessellation", "present_included":false,
                "p95_ms":p95,"p99_ms":p99,"budget_ms":8.33,"p99_budget_ms":12,"frame_count":240}]});
            let row = build_review_scenario(
                &scenario,
                &frame_rows(&payload),
                &[],
                &[],
                &[],
                false,
                false,
            );
            assert_eq!(row.promise_health == PromiseHealth::Fail, missed);
            assert_eq!(row.evidence.latency[0]["present_included"], false);
        }
    }

    #[test]
    fn promise_health_fails_even_when_coverage_is_complete() {
        let scenario = review_scenarios()
            .into_iter()
            .find(|scenario| scenario.id == "large_files")
            .unwrap();
        let row = build_review_scenario(
            &scenario,
            &[json!({
                "benchmark_key": "editor_scroll_frame_120hz",
                "measurement_contract":{"fixture_kind":"non_repeating","fixture_revision":2,"text_backing":"store","production_path":true,"code_path":"app","document_bytes":67108864},
                "workload_family": "file-load",
                "threshold_ms": 100.0,
                "budget_probe_ns": 125_000_000.0,
            })],
            &[CapacityScenario {
                scenario: "large_file_background_index_ceiling".into(),
                ceiling_reached: Some(false),
                samples: vec![CapacitySample {
                    workload_value: Some(shared::GB),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            &[json!({
                "scenario": "large_utf8_load_peak_memory",
                "samples": [{"workload_value": shared::GB}],
            })],
            &[json!({"id": "scroll_stress_profile", "available": true})],
            false,
            false,
        );
        assert_eq!(row.coverage_status, CoverageStatus::Thin);
        assert_eq!(row.promise_health, PromiseHealth::Fail);
        assert_eq!(row.budget_misses, 1);
    }

    #[test]
    fn synthetic_scale_evidence_is_unmeasured() {
        let scenario = review_scenarios()
            .into_iter()
            .find(|scenario| scenario.id == "many_tabs")
            .unwrap();
        let row = build_review_scenario(
            &scenario,
            &[],
            &[CapacityScenario {
                scenario: "tab_count_ceiling".into(),
                samples: vec![CapacitySample {
                    workload_value: Some(10_000),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            &[],
            &[],
            true,
            false,
        );
        assert_eq!(row.promise_health, PromiseHealth::Unmeasured);
        assert_eq!(row.scale_checks[0].status, ScaleCheckStatus::Unmeasured);
        assert!(!row.scale_checks[0].met);
    }

    #[test]
    fn partial_scale_evidence_and_other_operations_cannot_hide_early_failure() {
        let scenario = review_scenarios()
            .into_iter()
            .find(|s| s.id == "many_files")
            .unwrap();
        for early in [false, true] {
            let mut capacities = vec![CapacityScenario {
                scenario: "many_file_first_visible_ceiling".into(),
                ceiling_reached: Some(true),
                first_failure_workload: Some(if early { 5_000 } else { 50_000 }),
                last_successful_workload: Some(if early { 1_000 } else { 10_000 }),
                ..Default::default()
            }];
            if early {
                capacities.push(CapacityScenario {
                    scenario: "search_target_count_ceiling".into(),
                    ceiling_reached: Some(false),
                    last_successful_workload: Some(10_000),
                    samples: vec![CapacitySample {
                        workload_value: Some(10_000),
                        ..Default::default()
                    }],
                    ..Default::default()
                });
            }
            let row = build_review_scenario(
                &scenario,
                &[
                    json!({"benchmark_key":"search_current_completion_aggregate_size", "workload_family":"search", "threshold_ms":100.0, "budget_probe_ns":80_000_000.0}),
                ],
                &capacities,
                &[
                    json!({"scenario":"many_file_resource_tracking", "samples":[{"workload_value":10_000}]}),
                ],
                &[json!({"id":"search_all_tabs_profile", "available":true})],
                false,
                false,
            );
            assert_eq!(row.coverage_status, CoverageStatus::Thin);
            assert_eq!(
                row.promise_health,
                if early {
                    PromiseHealth::Fail
                } else {
                    PromiseHealth::AtRisk
                }
            );
            assert_eq!(row.ceilings_reached, 1);
            assert_eq!(row.scale_failures, usize::from(early));
            let check = &row.scale_checks[0];
            assert!(!check.met);
            assert_eq!(check.headroom_workload, None);
            assert_eq!(
                check.ceiling_status,
                if early {
                    CeilingStatus::FailedBeforePromise
                } else {
                    CeilingStatus::FailedAfterPromise
                }
            );
            if early {
                assert_eq!(
                    check.failed_capacity_scenarios,
                    ["many_file_first_visible_ceiling"]
                );
            }
        }
    }
}
