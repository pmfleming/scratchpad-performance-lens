//! `runs/<run-id>/fast-screen.json`: what a fast screen measured, what it
//! compared each coordinate with, what it repeated and why, the word each
//! ended with, the focused full check it ran (or the commands for it), and
//! the exit status. Never promise evidence.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SCHEMA_ID: &str = "fast_screen";
pub const SCHEMA_FILE: &str = "fast_screen.schema.json";
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct FastScreen {
    /// `FAST SCREEN | 93 selected | no promise evidence | …`: the first line
    /// of output.
    pub headline: String,
    pub schema_version: u32,
    pub run_id: String,
    /// `promises`, `frames` or `ab`.
    pub tool: String,
    /// Always false: a fast screen is never promise evidence.
    pub promise_evidence: bool,
    pub selected: usize,
    pub attempted: usize,
    /// The band floors used (factors either side).
    pub floors: BTreeMap<String, f64>,
    pub passes: Vec<FastPass>,
    pub quarantined: Vec<Quarantine>,
    /// Every coordinate, flagged first.
    pub rows: Vec<FastRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_check: Option<FullCheck>,
    /// Gates the first pass measured at the project's decided-failure
    /// factor times their budget or more (promise screens only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factor_failures: Option<super::factor_failures::FactorFailures>,
    /// How often a screen like this is wrong on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_rates: Option<ErrorRates>,
    /// Coordinates per word.
    pub counts: BTreeMap<String, usize>,
    pub status: FastStatus,
    /// The last line of output.
    pub last_line: String,
}

/// One pass: the first sweep (1), a repeat (2, 3), or a quarantined
/// block's replacement (attempt 1).
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct FastPass {
    pub pass: u32,
    pub attempt: u32,
    pub units: Vec<String>,
    /// Cases scored in this pass.
    pub scored_cases: Vec<String>,
    /// Cases rerun only because they share a fixture or producer: not scored.
    pub incidental_cases: Vec<String>,
    pub seconds: f64,
    pub directory: String,
}

/// A block whose first pass was not believed, and why.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct Quarantine {
    pub unit: String,
    pub reason: String,
    /// The replacement showed the same: those cases were seen twice.
    pub replacement_agreed: bool,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct FastRow {
    pub coordinate: String,
    pub case_id: String,
    /// `expected`, `unreferenced`, `known`, `changed`, `transient`,
    /// `unresolved` or `new_failure`.
    pub word: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<String>,
    pub reason: String,
    pub protocol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<RowReference>,
    /// Every scored observation, in order (none when missing).
    pub observations: Vec<Option<f64>>,
    pub marks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child: Option<ChildResult>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct RowReference {
    pub reference_id: String,
    pub value: Option<f64>,
    pub lower: Option<f64>,
    pub upper: Option<f64>,
    /// The band's factor either side.
    pub factor: f64,
    pub category: Option<String>,
    /// `history`, `pinned` or `fast`, with `provisional` and `stale`.
    pub label: String,
    pub source_run_id: Option<String>,
    pub unstable: bool,
}

/// The focused normal-protocol check of what the screen left changed,
/// unresolved or newly failing.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct FullCheck {
    /// The exact command (printed only with `--screen-only`).
    pub command: String,
    pub cases: Vec<String>,
    pub screen_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    /// The child run's own exit status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

/// One coordinate in the focused full check.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct ChildResult {
    pub run_id: String,
    pub value: Option<f64>,
    pub category: Option<String>,
    /// `confirms`, `clears` or `incomparable`.
    pub verdict: String,
    pub detail: String,
}

/// How often a screen with these floors is wrong on this machine, from the
/// A-against-A data in the store (or the stated fallback).
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct ErrorRates {
    pub source: String,
    /// The log spread used.
    pub spread: f64,
    pub factor: f64,
    /// An unchanged case: repeated (first observation outside).
    pub unchanged_repeated: f64,
    /// An unchanged case: still `changed` after the vote.
    pub unchanged_persists: f64,
    /// A real slowdown caught (`changed` slower), by size.
    pub caught: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct FastStatus {
    /// 0 nothing new and adverse remains; 1 a confirmed worsening, a new
    /// failure or a correctness fault; 3 not usable or unresolved.
    pub exit_code: i32,
    pub reasons: Vec<String>,
}
