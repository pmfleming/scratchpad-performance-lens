//! `splens plan --json`, and the selection a `measure` run records: which
//! inventory cases a run measures, which it does not and why, what it
//! builds and launches, and how long the store's history says it takes.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const SCHEMA_ID: &str = "selection_plan";
pub const SCHEMA_FILE: &str = "selection_plan.schema.json";
pub const SCHEMA_VERSION: u32 = 1;

/// Derived, never typed: `full` when every inventory case the tool measures
/// is selected and none is carried from another run.
#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunKind {
    #[default]
    Full,
    Partial,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseDisposition {
    /// Measured because the request selected it (or it runs with a case
    /// that was).
    Selected,
    /// Measured because the project declares it a control: not part of the
    /// request, it checks the machine and the reach of the change.
    Control,
    /// Not measured; the reason says why.
    NotSelected,
}

/// The selection flags as typed.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
pub struct SelectionRequest {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub promises: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gates: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_gates: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub benches: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cases: Vec<String>,
    /// `--scenario`, which narrows a resources, capacity or residency run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scenarios: Vec<String>,
    #[serde(default)]
    pub full: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
pub struct SelectionPlan {
    pub schema_version: u32,
    /// The `measure` selection: `promises`, `all` or a producer.
    pub tool: String,
    pub kind: RunKind,
    pub request: SelectionRequest,
    /// SHA-256 of the tool, the inventory and every case's disposition.
    pub digest: String,
    pub inventory_id: String,
    /// Gates whose every case the tool measures is run.
    pub gates_run: usize,
    /// Gates the tool measures in a full run.
    pub gates_total: usize,
    /// Cases the tool measures in a full run.
    pub cases_required: usize,
    pub cases_selected: usize,
    pub cases_control: usize,
    pub promises: Vec<PromiseSelection>,
    pub gates: Vec<GateSelection>,
    pub cases: Vec<CaseSelection>,
    /// The producers the run runs, in order.
    pub producers: Vec<String>,
    pub builds: PlannedBuilds,
    pub launches: Vec<PlannedLaunch>,
    pub controls: ControlsPlan,
    pub expected: ExpectedTime,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
pub struct PromiseSelection {
    pub id: String,
    /// Evaluated: requested, with every case of its closure the tool
    /// measures selected. Otherwise the review reports it `not_evaluated`.
    pub evaluated: bool,
    pub closure_cases: usize,
    pub selected_cases: usize,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
pub struct GateSelection {
    pub id: String,
    /// Every case of the gate the tool measures is run (selected or control).
    pub run: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
pub struct CaseSelection {
    pub case_id: String,
    pub disposition: CaseDisposition,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct PlannedBuilds {
    pub probes: Vec<String>,
    pub benches: Vec<String>,
}

/// One launch the run makes, as far as the plan can know it: near-budget
/// repeats and declared minimum launches add more.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
pub struct PlannedLaunch {
    pub producer: String,
    pub executable: String,
    pub cases: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct ControlsPlan {
    /// Every case the project declares a control.
    pub declared: Vec<String>,
    /// What the plan says about controls (none declared, none added to a full run).
    pub note: String,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct ExpectedTime {
    /// Launch seconds the store's history gives for this selection; none
    /// without history. Builds and the lens's own work are not included.
    pub seconds: Option<f64>,
    /// Which runs the history came from, or "no history".
    pub basis: String,
    pub producers: Vec<ProducerTime>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
pub struct ProducerTime {
    pub tool: String,
    pub seconds: Option<f64>,
    /// Cases with no history in the runs used.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without_history: Vec<String>,
    /// How the time was derived, when it is rougher than recorded launch times.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// What one run measured, as its run record and review state it: enough to
/// establish whether its evidence covers the whole of its tool.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
pub struct RunScope {
    pub run_id: String,
    /// The `measure` selection: `promises`, `all` or a producer.
    pub tool: String,
    pub kind: RunKind,
    /// The plan's digest; absent when the project has no inventory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inventory_id: Option<String>,
    pub gates_run: usize,
    pub gates_total: usize,
    /// Cases whose result was taken from another run (none yet: no run carries any).
    pub carried: usize,
    /// The promises the run can evaluate.
    pub evaluated_promises: Vec<String>,
    pub request: SelectionRequest,
    /// The run's own directory, relative to the output directory.
    pub directory: String,
}
