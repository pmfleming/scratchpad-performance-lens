use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const SCHEMA_ID: &str = "performance_review";
pub const SCHEMA_FILE: &str = "performance_review.schema.json";

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GateOutcome {
    pub id: String,
    pub kind: String,
    pub shared_with: Vec<String>,
    pub declaration: crate::outcomes::Outcome,
    pub budget: Value,
    pub promised_scale: Vec<Value>,
    pub verdict: String,
    pub observation_status: String,
    pub observation_errors: Vec<String>,
    pub memory_assessments: Vec<Value>,
    /// The hash control's drift (larger median over smaller) around the
    /// producer that measured the gate, when the run recorded one: shown
    /// beside the verdict even under the 1.25 that makes it noisy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_drift: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct PerformanceReviewArtifact {
    #[serde(default)]
    pub residency_diagnostics: Value,
    #[serde(default)]
    pub outcome_matrix: Vec<GateOutcome>,
    pub meta: PerformanceReviewMeta,
    pub summary: PerformanceReviewSummary,
    pub target_promises: Vec<String>,
    pub promise_count: usize,
    pub promise_registry: Vec<PromiseRegistryEntry>,
    pub scenarios: Vec<PerformanceReviewScenario>,
    pub opportunities: Vec<String>,
    pub presentation: Presentation,
    pub coordinated_triage: Vec<Value>,
    /// Gates measured at the project's decided-failure factor times their
    /// budget or more (empty, and `declared` false, when it declares none).
    #[serde(default)]
    pub factor_failures: crate::artifacts::factor_failures::FactorFailures,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct PerformanceReviewMeta {
    #[serde(default)]
    pub noisy_sources: Vec<String>,
    pub generated_from: String,
    pub source_artifacts: Vec<SourceArtifactStatus>,
    pub scenario_model: String,
    pub probe_classes: BTreeMap<String, ProbeClass>,
    /// What the run that wrote the review measured: full or partial, its gate
    /// count, and the promises it can evaluate. Absent in reviews written
    /// outside a `measure` run or before runs recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_scope: Option<crate::artifacts::selection_plan::RunScope>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
pub struct SourceArtifactStatus {
    pub id: String,
    pub path: String,
    pub available: bool,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct ProbeClass {
    pub label: String,
    pub purpose: String,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct PerformanceReviewSummary {
    #[serde(default)]
    pub unique_failing_gate_count: usize,
    #[serde(default)]
    pub unique_failing_gates: Vec<String>,
    pub scenario_count: usize,
    pub covered_scenarios: usize,
    pub thin_scenarios: usize,
    pub missing_scenarios: usize,
    pub coverage_gaps: usize,
    pub missing_scale_targets: usize,
    pub budget_misses: usize,
    pub ceilings_reached: usize,
    pub implementation_count: usize,
    pub ceiling_health_probes: usize,
    pub targeted_path_probes: usize,
    pub latency_rows: usize,
    pub capacity_rows: usize,
    pub resource_rows: usize,
    pub flamegraph_rows: usize,
    pub promise_health: PromiseHealthSummary,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct PromiseHealthSummary {
    pub pass: usize,
    #[serde(default)]
    pub passing_but_regressed: usize,
    pub at_risk: usize,
    pub fail: usize,
    pub unmeasured: usize,
    /// Promises a partial run did not evaluate.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub not_evaluated: usize,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct PromiseRegistryEntry {
    pub scenario_id: String,
    pub title: String,
    pub promise: String,
    pub scale_targets: Vec<PromisedScale>,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct PerformanceReviewScenario {
    pub id: String,
    pub title: String,
    pub promise: String,
    pub promise_health: PromiseHealth,
    #[serde(default)]
    pub baseline_comparison: BaselineComparison,
    pub synthetic_evidence: bool,
    pub coverage_status: CoverageStatus,
    pub coverage_score: f64,
    pub axes: CoverageAxes,
    pub promised_scale: Vec<PromisedScale>,
    pub scale_checks: Vec<ScaleCheck>,
    pub gaps: Vec<String>,
    pub opportunities: Vec<String>,
    pub implementations: Vec<Value>,
    pub implementation_count: usize,
    pub measurement_split: MeasurementSplit,
    pub budget_misses: usize,
    pub ceilings_reached: usize,
    pub scale_failures: usize,
    pub max_latency_ms: Option<f64>,
    pub peak_working_set_bytes: Option<i64>,
    pub evidence: ScenarioEvidence,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PromiseHealth {
    Pass,
    PassingButRegressed,
    AtRisk,
    Fail,
    Unmeasured,
    /// A partial run did not select every case the promise rests on: it says
    /// nothing about the promise. Distinct from `unmeasured` (attempted,
    /// evidence missing or unusable).
    NotEvaluated,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageStatus {
    Covered,
    Thin,
    Missing,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct CoverageAxes {
    pub speed: CoverageAxis,
    pub capacity: CoverageAxis,
    pub resource: CoverageAxis,
    pub profiles: CoverageAxis,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct CoverageAxis {
    pub required: bool,
    pub covered: bool,
    pub count: usize,
    #[serde(default)]
    pub available_count: usize,
    #[serde(default)]
    pub valid_count: usize,
    #[serde(default)]
    pub expected_count: usize,
    #[serde(default)]
    pub missing_evidence: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct PromisedScale {
    pub id: String,
    pub label: String,
    pub minimum: i64,
    pub unit: String,
    pub capacity_scenarios: Vec<String>,
    pub resource_scenarios: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct ScaleCheck {
    pub id: String,
    pub label: String,
    pub minimum: i64,
    pub unit: String,
    pub max_workload_value: Option<i64>,
    pub first_failure_workload: Option<i64>,
    pub last_successful_workload: Option<i64>,
    pub headroom_workload: Option<i64>,
    pub evidence_count: usize,
    pub failed_capacity_scenarios: Vec<String>,
    pub synthetic: bool,
    pub met: bool,
    pub ceiling_status: CeilingStatus,
    pub status: ScaleCheckStatus,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaleCheckStatus {
    Met,
    Missing,
    Unmeasured,
    FailedBeforePromise,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CeilingStatus {
    NotReached,
    FailedAfterPromise,
    FailedBeforePromise,
    Unmeasured,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct MeasurementSplit {
    pub ceiling_health: MeasurementClassSummary,
    pub targeted_path: MeasurementClassSummary,
    pub diagnostic_profile: MeasurementClassSummary,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct MeasurementClassSummary {
    pub label: String,
    pub purpose: String,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ceilings_reached: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_misses: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct ScenarioEvidence {
    pub latency: Vec<Value>,
    pub capacity: Vec<Value>,
    pub resources: Vec<Value>,
    pub profiles: Vec<Value>,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct Presentation {
    pub notes: Vec<String>,
    pub primary_view: String,
    pub secondary_view: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RegressionStatus {
    #[default]
    NoBaseline,
    Noisy,
    Stable,
    Regressed,
    EnvironmentMismatch,
    EvidenceMismatch,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct BaselineComparison {
    pub status: RegressionStatus,
    pub compared_measurements: usize,
    pub regressed_measurements: Vec<String>,
    pub worst_ratio: Option<f64>,
    /// Gates of the reference a partial run did not measure, so did not compare.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_compared: Vec<String>,
}
