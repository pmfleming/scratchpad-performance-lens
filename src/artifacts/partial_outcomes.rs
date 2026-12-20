//! `runs/<run-id>/partial-outcomes.json`: what a partial run measured, what
//! it did not, and the exit status it ends with. Never a promise verdict for
//! what it did not run.
use super::performance_review::PromiseHealth;
use super::selection_plan::RunScope;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const SCHEMA_ID: &str = "partial_outcomes";
pub const SCHEMA_FILE: &str = "partial_outcomes.schema.json";
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct PartialOutcomes {
    /// `12 of 60 gates run; 48 not run`: first, so it is the first line.
    pub headline: String,
    pub schema_version: u32,
    pub run_scope: RunScope,
    /// Every promise: its health when the run evaluated it, else `not_evaluated`.
    pub promises: Vec<PartialPromise>,
    /// Every gate the tool measures in a full run.
    pub gates: Vec<PartialGate>,
    /// Gates this run's evidence shows failing (a case measured on its own
    /// included: a real failure is never hidden).
    pub failing_gates: Vec<String>,
    pub comparison: PartialComparison,
    pub controls: Vec<ControlCheck>,
    /// Gates this run measured at the project's decided-failure factor
    /// times their budget or more.
    #[serde(default)]
    pub factor_failures: super::factor_failures::FactorFailures,
    /// The hash control's drift around each timed producer (larger median
    /// over smaller), by artifact, whatever its size.
    #[serde(default)]
    pub control_drift: std::collections::BTreeMap<String, f64>,
    /// When the review could not be evaluated, why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_error: Option<String>,
    pub status: PartialStatus,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
pub struct PartialPromise {
    pub id: String,
    pub health: PromiseHealth,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct PartialGate {
    pub id: String,
    pub run: bool,
    /// This run's verdict for a gate it ran: `pass`, `fail`, `uncertain` or
    /// `unmeasured`; `not_run` otherwise.
    pub verdict: String,
    /// The gate's verdict in the latest full run in the run store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_full: Option<LastFullVerdict>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct LastFullVerdict {
    pub verdict: String,
    pub run_id: String,
    /// UTC date and time the run started.
    pub started: String,
}

/// The run against the accepted baseline, over what both measured.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct PartialComparison {
    /// The accepted baseline compared with, or none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    pub compared_measurements: usize,
    pub regressed_measurements: Vec<String>,
    /// Reference gates the run did not measure, so did not compare.
    pub gates_not_compared: Vec<String>,
}

/// A control case against its reference on this machine.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct ControlCheck {
    pub case_id: String,
    /// `quiet`, `drifted` or `unchecked`.
    pub status: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct PartialStatus {
    /// 0 every selected gate passed and none regressed, controls quiet; 1 a
    /// gate failed or regressed or a producer failed; 3 the measurement is
    /// not usable to decide.
    pub exit_code: i32,
    pub reasons: Vec<String>,
}
