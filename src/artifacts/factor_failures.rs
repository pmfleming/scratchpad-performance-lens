//! Gates measured at the project's decided-failure factor times their
//! budget or more: part of `performance_review.json`,
//! `partial-outcomes.json` and `fast-screen.json`.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct FactorFailures {
    /// The project's top-level `decided_failure_factor`, when it declares one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factor: Option<f64>,
    /// Whether the project declares a factor anywhere (top level or on a
    /// budget); when not, nothing is highlighted.
    pub declared: bool,
    /// Worst first.
    pub entries: Vec<FactorFailure>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct FactorFailure {
    /// The promises resting on the gate.
    pub promises: Vec<String>,
    /// The gate's inventory case id.
    pub gate: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workload: Option<f64>,
    /// What was measured (`mean`, `median`, `p95_ms`, `elapsed_ns`, …).
    pub metric: String,
    pub value: f64,
    pub budget: f64,
    pub unit: String,
    /// Value over budget.
    pub multiple: f64,
    /// The factor that applied.
    pub factor: f64,
    /// The lens stopped the launch on this decided failure.
    pub stopped: bool,
    /// The step ran into its time limit: the value is how long it ran, a
    /// lower bound, not a measurement.
    #[serde(default)]
    pub timed_out: bool,
    /// The larger workloads the stopped launch did not attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_attempted: Option<String>,
}
