//! `frame_cases.json`: what `splens measure frames` measured: every listed
//! development case (selected or not), the launches, and per measured case
//! Criterion's samples summarised and the editor frame bench's own report.
//! A development measurement: never promise evidence.
use super::selection_plan::RunKind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const SCHEMA_ID: &str = "frame_cases";
pub const SCHEMA_FILE: &str = "frame_cases.schema.json";
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct FrameCasesArtifact {
    pub schema_version: u32,
    /// Always `development`.
    pub purpose: String,
    /// Says that these numbers are not promise evidence.
    pub note: String,
    pub run_id: String,
    pub kind: RunKind,
    pub request: FrameRequest,
    /// How each case's value is computed from its samples.
    pub statistic: String,
    pub windows: WindowsRecord,
    pub executables: Vec<ExecutableRecord>,
    pub listed_cases: usize,
    pub control: ControlRecord,
    pub launches: Vec<FrameLaunchRecord>,
    pub cases: Vec<FrameCaseRecord>,
    /// Listed cases the run did not measure, with why.
    pub not_selected: Vec<NotSelected>,
}

/// The selection flags as given, and what each `--case-glob` matched.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct FrameRequest {
    pub benches: Vec<String>,
    pub cases: Vec<String>,
    pub case_globs: Vec<GlobMatch>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct GlobMatch {
    pub pattern: String,
    pub matched: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct WindowsRecord {
    /// `suite` (the suite's own windows) or `given` (on the command line).
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_up_seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measurement_seconds: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct ExecutableRecord {
    pub suite: String,
    pub path: String,
    pub sha256: String,
    pub length_bytes: u64,
}

/// The fixed hash control around the launches (`environment::control`).
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct ControlRecord {
    /// `stable`, `noisy` or `unknown`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_ratio: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct FrameLaunchRecord {
    pub suite: String,
    pub arguments: Vec<String>,
    pub seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    /// Given windows: whether the samples show them used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_honoured: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct FrameCaseRecord {
    /// `development/SUITE/GROUP/PARAMETER`.
    pub case_id: String,
    pub suite: String,
    pub criterion_id: String,
    pub sample_count: usize,
    /// The statistic: median over samples of the time per iteration.
    pub median_ns: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion_mean_ns: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<FrameReportRecord>,
}

/// The editor frame bench's own report of a case.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct FrameReportRecord {
    pub frame_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p95_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over_budget: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<bool>,
    /// Every Markdown work counter stayed zero (asserted by the bench for
    /// Markdown-off cases).
    pub markdown_work_zero: bool,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct NotSelected {
    pub case_id: String,
    pub reason: String,
}
