//! `runs/<run-id>/ab_comparison.json` (and `splens ab --json`): two builds
//! compared on development frame cases in interleaved ABBA blocks. A
//! development comparison: never promise evidence, never a gate or a
//! baseline.
use super::frame_cases::{ExecutableRecord, FrameRequest, WindowsRecord};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SCHEMA_ID: &str = "ab_comparison";
pub const SCHEMA_FILE: &str = "ab_comparison.schema.json";
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct AbComparisonArtifact {
    pub schema_version: u32,
    /// Always `ab`.
    pub purpose: String,
    /// Says that these numbers are not promise evidence.
    pub note: String,
    pub run_id: String,
    pub base: AbSide,
    pub candidate: AbSide,
    pub request: FrameRequest,
    /// How each launch's value is computed from its samples.
    pub statistic: String,
    pub interval_method: String,
    pub windows: WindowsRecord,
    /// Given windows: `false` when a launch measured longer than asked (a
    /// suite that sets its windows per group); the comparison is then at
    /// the suite's own windows, the same on both sides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_honoured: Option<bool>,
    pub seed: u64,
    pub rounds_cap: usize,
    pub block_seconds: f64,
    pub blocks: usize,
    pub launches: usize,
    pub wall_seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_from: Option<String>,
    /// Blocks taken from the interrupted run instead of run again.
    pub carried: Vec<CarriedBlock>,
    /// Some carried block ran before the machine last restarted.
    pub spans_boot: bool,
    /// One per compared case, sorted by effect (largest slowdown first).
    pub cases: Vec<AbCase>,
    /// Cases per verdict.
    pub counts: BTreeMap<String, usize>,
    /// Cases whose two orders differ by more than twice their threshold.
    pub orders_disagree: Vec<String>,
    /// Selected cases one side does not list: left out of the comparison.
    pub missing: Vec<MissingCase>,
    pub status: AbStatus,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct AbSide {
    pub label: String,
    /// Where it came from: a checkout, a revision (and the checkout the lens
    /// built it in) or prebuilt executables.
    pub origin: serde_json::Value,
    pub executables: Vec<ExecutableRecord>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct CarriedBlock {
    pub block: i64,
    pub round: i64,
    pub attempt: i64,
    pub from_run: String,
    /// It ran in another boot of the machine.
    pub other_boot: bool,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct AbCase {
    pub case_id: String,
    pub suite: String,
    pub criterion_id: String,
    pub rounds: usize,
    /// candidate / base; absent when the case could not be compared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lower: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upper: Option<f64>,
    /// The ratio over the halves where the base ran first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_first_ratio: Option<f64>,
    /// The ratio over the halves where the candidate ran first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_first_ratio: Option<f64>,
    /// A fraction of the base: `same` inside ±threshold.
    pub threshold: f64,
    pub threshold_source: String,
    /// `same`, `slower`, `faster`, `undecided` or `failed`.
    pub verdict: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct MissingCase {
    pub case_id: String,
    /// The side that lists it.
    pub listed_by: String,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct AbStatus {
    /// 0 no case slower; 1 a case slower; 3 not usable.
    pub exit_code: i32,
    pub reasons: Vec<String>,
}
