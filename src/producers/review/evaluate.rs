//! The performance review computed from its inputs, under the run's scope.
//!
//! Reading (with provenance, from the output directory) is separate from
//! evaluating, so that a full and a partial evaluation of the same stored
//! inputs can be compared case for case.
use super::super::common::{scenarios_array, values_array, AnalysisInputs};
use super::super::flamegraphs::fallback_flamegraphs;
use super::evidence::{
    over_budget_latency, payload_synthetic, resource_contract_failed, source_status, unique_rows,
};
use super::registry::{probe_classes, promised_scale_payload, review_scenarios, ReviewScenario};
use super::{build_review_scenario, frame_rows, noise, outcomes, validate_registry};
use crate::artifacts::capacity_report::{CapacityReportArtifact, CapacityScenario};
use crate::artifacts::performance_review::{
    CoverageStatus, GateOutcome, PerformanceReviewArtifact, PerformanceReviewMeta,
    PerformanceReviewScenario, PerformanceReviewSummary, Presentation, PromiseHealth,
    PromiseHealthSummary, PromiseRegistryEntry, SourceArtifactStatus,
};
use crate::config::LensConfig;
use crate::selection::active::ReviewScope;
use crate::shared;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// Every artifact the review reads, and what their sidecars say.
#[derive(Clone)]
pub(crate) struct ReviewInputs {
    pub(crate) slowspots: Value,
    pub(crate) search: Value,
    pub(crate) capacity: CapacityReportArtifact,
    pub(crate) resources: Value,
    pub(crate) flamegraphs: Value,
    pub(crate) speed_report: Value,
    pub(crate) frame_metrics: Value,
    pub(crate) workflows: Value,
    pub(crate) residency: Value,
    pub(crate) manifest: Value,
    pub(crate) source_artifacts: Vec<SourceArtifactStatus>,
    /// Measurement sources whose sidecar says the run was noisy.
    pub(crate) noisy_sources: Vec<String>,
}

/// Compares a promise with the accepted baseline; `evaluated` is false for
/// a promise a partial run did not evaluate.
pub(crate) type Annotate<'a> = &'a dyn Fn(&mut PerformanceReviewScenario, bool) -> Result<()>;

/// Reads the review's inputs from the output directory, each only when its
/// provenance is current, and the run's context.
pub(crate) fn read(config: &LensConfig) -> Result<(ReviewInputs, Value)> {
    let inputs = AnalysisInputs::new(config);
    let capacity = serde_json::from_value::<CapacityReportArtifact>(inputs.read(
        "capacity_report.json",
        serde_json::to_value(CapacityReportArtifact::default())?,
    ))
    .context("capacity_report.json has an incompatible capacity schema")?;
    validate_registry(&config.project_root)?;
    let source_artifacts = source_status(config, &inputs.context);
    let noisy_sources = noisy_sources(&source_artifacts);
    let manifest: Value = serde_json::from_slice(&std::fs::read(
        config
            .project_root
            .join("benches/measurement_manifest.json"),
    )?)?;
    let read = ReviewInputs {
        capacity,
        slowspots: inputs.read("slowspots.json", json!([])),
        search: inputs.read("search_speed.json", json!([])),
        resources: inputs.read("resource_profiles.json", json!({"scenarios": []})),
        flamegraphs: inputs.read(
            "flamegraphs.json",
            fallback_flamegraphs(&config.output_dir.join("flamegraphs")),
        ),
        speed_report: inputs.read("speed_efficiency_report.json", json!({})),
        frame_metrics: inputs.read("frame_metrics.json", json!({"scenarios": []})),
        workflows: inputs.read("search_workflow_metrics.json", json!({"scenarios": []})),
        residency: inputs.read("residency_ladder.json", json!(null)),
        manifest,
        source_artifacts,
        noisy_sources,
    };
    Ok((read, inputs.context))
}

/// Measurement sources whose sidecar records noisy controls.
fn noisy_sources(sources: &[SourceArtifactStatus]) -> Vec<String> {
    sources
        .iter()
        .filter(|source| source.available && noise::is_measurement_source(&source.id))
        .filter_map(|source| {
            let path = std::path::Path::new(&source.path);
            let meta =
                shared::read_json(&crate::provenance::sidecar(path)).into_value_or(json!({}));
            (meta["measurement_quality"]["status"] == "noisy").then(|| source.id.clone())
        })
        .collect()
}

/// The rows the promises are judged on.
struct Rows<'a> {
    frames: Vec<Value>,
    latency: Vec<Value>,
    capacity: &'a [CapacityScenario],
    resources: &'a [Value],
    capacity_synthetic: bool,
    resources_synthetic: bool,
}

impl<'a> Rows<'a> {
    fn of(inputs: &'a ReviewInputs) -> Self {
        let frames = frame_rows(&inputs.frame_metrics);
        let latency = unique_rows(
            values_array(&inputs.slowspots)
                .iter()
                .chain(values_array(&inputs.search))
                .chain(scenarios_array(&inputs.workflows))
                .cloned()
                .chain(frames.iter().cloned())
                .collect(),
        );
        Self {
            frames,
            latency,
            capacity: &inputs.capacity.scenarios,
            resources: scenarios_array(&inputs.resources),
            capacity_synthetic: inputs.capacity.meta.synthetic,
            resources_synthetic: payload_synthetic(&inputs.resources),
        }
    }

    fn scenario(
        &self,
        scenario: &ReviewScenario,
        flamegraphs: &Value,
    ) -> PerformanceReviewScenario {
        build_review_scenario(
            scenario,
            &self.latency,
            self.capacity,
            self.resources,
            values_array(flamegraphs),
            self.capacity_synthetic,
            self.resources_synthetic,
        )
    }
}

/// The review of `inputs`. Under a partial scope a promise the run did not
/// evaluate is `not_evaluated` and a gate it did not run is `not_run`.
pub(crate) fn evaluate(
    inputs: &ReviewInputs,
    scope: Option<&ReviewScope>,
    annotate: Annotate<'_>,
) -> Result<PerformanceReviewArtifact> {
    let rows = Rows::of(inputs);
    let definitions = review_scenarios();
    let mut scenarios: Vec<_> = definitions
        .iter()
        .map(|definition| rows.scenario(definition, &inputs.flamegraphs))
        .collect();
    let noisy = flag_noise(inputs, &rows, &definitions, &mut scenarios, scope, annotate)?;
    let mut matrix = outcomes::matrix(
        &inputs.manifest,
        &rows.latency,
        rows.capacity,
        rows.resources,
    )?;
    if let Some(scope) = scope.filter(|scope| scope.partial()) {
        apply_scope(scope, &mut scenarios, &mut matrix);
    }
    let failing = failing_gates(inputs, &rows, &definitions, &scenarios, &matrix);
    Ok(assemble(
        inputs,
        &rows,
        &definitions,
        scenarios,
        matrix,
        failing,
        noisy,
        scope,
    ))
}

/// Flags each promise whose evidence comes from noisy controls; compares
/// the others with the accepted baseline. Returns the noisy sources seen.
fn flag_noise(
    inputs: &ReviewInputs,
    rows: &Rows<'_>,
    definitions: &[ReviewScenario],
    scenarios: &mut [PerformanceReviewScenario],
    scope: Option<&ReviewScope>,
    annotate: Annotate<'_>,
) -> Result<Vec<String>> {
    let latency_sources = [
        ("slowspots", values_array(&inputs.slowspots)),
        ("search_speed", values_array(&inputs.search)),
        ("frame_metrics", rows.frames.as_slice()),
        ("search_workflows", scenarios_array(&inputs.workflows)),
    ];
    let mut observed = BTreeSet::new();
    for (definition, scenario) in definitions.iter().zip(scenarios) {
        let relevant = noise::relevant_sources(
            definition,
            &inputs.noisy_sources,
            &latency_sources,
            rows.capacity,
            rows.resources,
        );
        if relevant.is_empty() {
            let evaluated = scope.is_none_or(|scope| scope.evaluates(definition.id));
            annotate(scenario, evaluated)?;
        } else {
            observed.extend(relevant.iter().map(|s| s.to_string()));
            noise::flag(scenario, &relevant);
        }
    }
    Ok(observed.into_iter().collect())
}

fn apply_scope(
    scope: &ReviewScope,
    scenarios: &mut [PerformanceReviewScenario],
    matrix: &mut [GateOutcome],
) {
    for scenario in scenarios.iter_mut() {
        if !scope.evaluates(&scenario.id) {
            scenario.promise_health = PromiseHealth::NotEvaluated;
        }
    }
    for gate in matrix.iter_mut() {
        if scope
            .not_run
            .contains(&format!("{}/{}", gate.kind, gate.id))
        {
            gate.verdict = "not_run".into();
        }
    }
}

/// Every gate this run's evidence shows failing, once.
fn failing_gates(
    inputs: &ReviewInputs,
    rows: &Rows<'_>,
    definitions: &[ReviewScenario],
    scenarios: &[PerformanceReviewScenario],
    matrix: &[GateOutcome],
) -> Vec<String> {
    let mut failing: BTreeSet<String> = matrix
        .iter()
        .filter(|r| r.verdict == "fail" && !r.shared_with.is_empty())
        .map(|r| format!("{}/{}", r.kind, r.id))
        .collect();
    for (definition, row) in definitions.iter().zip(scenarios) {
        failing.extend(failing_latency(&inputs.manifest, definition, row));
        if !rows.resources_synthetic {
            failing.extend(
                row.evidence
                    .resources
                    .iter()
                    .filter(|e| resource_contract_failed(e))
                    .map(|evidence| {
                        format!(
                            "resource_budgets/{}",
                            evidence["scenario"].as_str().unwrap_or("unknown")
                        )
                    }),
            );
        }
    }
    failing.into_iter().collect()
}

/// A promise's required latency gates its evidence shows over budget.
fn failing_latency(
    manifest: &Value,
    definition: &ReviewScenario,
    row: &PerformanceReviewScenario,
) -> Vec<String> {
    row.evidence
        .latency
        .iter()
        .filter_map(|evidence| {
            let id = evidence["benchmark_key"].as_str().unwrap_or("");
            let failed = definition.benchmark_keys.contains(&id)
                && crate::measurement_contract::eligible(id, &evidence["measurement_contract"])
                && over_budget_latency(&evidence);
            failed.then(|| {
                let kind = if manifest["probe_measurements"].get(id).is_some() {
                    "probe_measurements"
                } else {
                    "criterion"
                };
                format!("{kind}/{id}")
            })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn assemble(
    inputs: &ReviewInputs,
    rows: &Rows<'_>,
    definitions: &[ReviewScenario],
    scenarios: Vec<PerformanceReviewScenario>,
    outcome_matrix: Vec<GateOutcome>,
    unique_failing_gates: Vec<String>,
    noisy_sources: Vec<String>,
    scope: Option<&ReviewScope>,
) -> PerformanceReviewArtifact {
    let target_promises: Vec<_> = definitions.iter().map(|s| s.promise.to_string()).collect();
    PerformanceReviewArtifact {
        residency_diagnostics: residency(&inputs.residency),
        outcome_matrix,
        meta: PerformanceReviewMeta {
            noisy_sources,
            generated_from: "rust:performance_review".to_string(),
            source_artifacts: inputs.source_artifacts.clone(),
            scenario_model: "scenario-first performance coverage".to_string(),
            probe_classes: probe_classes(),
            run_scope: scope.map(|scope| scope.scope.clone()),
        },
        summary: summary(inputs, rows, &scenarios, unique_failing_gates),
        promise_count: target_promises.len(),
        target_promises,
        promise_registry: registry(definitions),
        scenarios,
        opportunities: Vec::new(),
        presentation: presentation(),
        coordinated_triage: inputs
            .speed_report
            .get("triage")
            .and_then(Value::as_array)
            .map(|rows| rows.iter().take(5).cloned().collect::<Vec<_>>())
            .unwrap_or_default(),
        factor_failures: Default::default(),
    }
}

fn residency(diagnostics: &Value) -> Value {
    if diagnostics.is_null() {
        json!({"status":"missing","promise_eligible":false})
    } else {
        json!({"status":if diagnostics["complete"] == true {"complete"} else {"incomplete"},"promise_eligible":false,"source_context":diagnostics["source_context"],"groups":diagnostics["groups"],"gaps":diagnostics["gaps"]})
    }
}

fn registry(definitions: &[ReviewScenario]) -> Vec<PromiseRegistryEntry> {
    definitions
        .iter()
        .map(|scenario| PromiseRegistryEntry {
            scenario_id: scenario.id.to_string(),
            title: scenario.title.to_string(),
            promise: scenario.promise.to_string(),
            scale_targets: promised_scale_payload(scenario),
        })
        .collect()
}

fn presentation() -> Presentation {
    Presentation {
        notes: vec![
            "Lead with scenario coverage before raw dataset tables.".to_string(),
            "Keep ceiling probes and targeted path probes visually separate: ceilings prove promise health; targeted paths validate changes.".to_string(),
            "Keep latency, capacity, resources, and flamegraphs available as drill-down evidence.".to_string(),
        ],
        primary_view: "coverage_matrix".to_string(),
        secondary_view: "scenario_drilldown".to_string(),
    }
}

fn summary(
    inputs: &ReviewInputs,
    rows: &Rows<'_>,
    scenarios: &[PerformanceReviewScenario],
    unique_failing_gates: Vec<String>,
) -> PerformanceReviewSummary {
    let coverage = |status| {
        scenarios
            .iter()
            .filter(|row| row.coverage_status == status)
            .count()
    };
    let (covered, thin) = (
        coverage(CoverageStatus::Covered),
        coverage(CoverageStatus::Thin),
    );
    PerformanceReviewSummary {
        scenario_count: scenarios.len(),
        covered_scenarios: covered,
        thin_scenarios: thin,
        missing_scenarios: scenarios.len() - covered - thin,
        coverage_gaps: scenarios.iter().map(|row| row.gaps.len()).sum(),
        missing_scale_targets: scenarios
            .iter()
            .flat_map(|row| &row.scale_checks)
            .filter(|check| !check.met)
            .count(),
        budget_misses: scenarios.iter().map(|row| row.budget_misses).sum(),
        unique_failing_gate_count: unique_failing_gates.len(),
        unique_failing_gates,
        ceilings_reached: scenarios.iter().map(|row| row.ceilings_reached).sum(),
        implementation_count: scenarios.iter().map(|row| row.implementation_count).sum(),
        ceiling_health_probes: rows.capacity.len(),
        targeted_path_probes: rows.latency.len() + rows.resources.len(),
        latency_rows: rows.latency.len(),
        capacity_rows: rows.capacity.len(),
        resource_rows: rows.resources.len(),
        flamegraph_rows: values_array(&inputs.flamegraphs).len(),
        promise_health: health_summary(scenarios),
    }
}

fn health_summary(scenarios: &[PerformanceReviewScenario]) -> PromiseHealthSummary {
    let count = |health| {
        scenarios
            .iter()
            .filter(|row| row.promise_health == health)
            .count()
    };
    PromiseHealthSummary {
        passing_but_regressed: count(PromiseHealth::PassingButRegressed),
        pass: count(PromiseHealth::Pass),
        at_risk: count(PromiseHealth::AtRisk),
        fail: count(PromiseHealth::Fail),
        unmeasured: count(PromiseHealth::Unmeasured),
        not_evaluated: count(PromiseHealth::NotEvaluated),
    }
}
