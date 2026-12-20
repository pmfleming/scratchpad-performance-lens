//! `measure_run.json`: the lens's own cost of one `measure` invocation.
//! Runner cost is diagnostic metadata, never application latency or promise proof.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const SCHEMA_ID: &str = "measure_run";
pub const SCHEMA_FILE: &str = "measure_run.schema.json";
pub const SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    #[default]
    Running,
    Completed,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProducerStatus {
    #[default]
    Pending,
    Running,
    Completed,
    Failed,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct MeasureRunArtifact {
    pub schema_version: u32,
    pub selection: String,
    /// Unix seconds at the start of the invocation.
    pub started_at: f64,
    pub status: RunStatus,
    pub measurement_scope: String,
    pub promise_evidence: bool,
    /// Monotonic seconds for the whole invocation, once it has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_seconds: Option<f64>,
    /// `elapsed_seconds` less every producer's elapsed time and every
    /// run-level span: time no span accounts for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattributed_seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub producers: Vec<ProducerRun>,
    /// Spans outside any producer, such as builds made once for the run.
    #[serde(default)]
    pub phases: Vec<PhaseSpan>,
    /// Exclusive seconds per span kind over the run-level and producer spans,
    /// largest first; with each producer's and the run's unattributed time
    /// they add up to `elapsed_seconds`.
    #[serde(default)]
    pub phase_totals: Vec<PhaseTotal>,
    /// Every executable the run built to launch, as Cargo reported it.
    #[serde(default)]
    pub executables: Vec<ExecutableIdentity>,
    /// The machine lock the run took or ran under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_lock: Option<MachineLockRecord>,
    /// Whether the sources stayed as the run found them after its builds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_check: Option<SourceCheck>,
    /// Where the run's rows went in the run store, and whether they all did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<StoreRecord>,
    /// What the run selected: full or partial, its plan digest and gate count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_scope: Option<crate::artifacts::selection_plan::RunScope>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct ProducerRun {
    pub tool: String,
    pub artifact: String,
    pub status: ProducerStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<f64>,
    pub elapsed_seconds: Option<f64>,
    /// `elapsed_seconds` less the producer's outermost spans: its own
    /// in-process analysis and bookkeeping that no span names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattributed_seconds: Option<f64>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion_cache_requested: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_scenarios: Option<Vec<String>>,
    #[serde(default)]
    pub phases: Vec<PhaseSpan>,
}

/// What a span measured.
#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseKind {
    /// A Cargo build or `cargo bench --no-run`.
    #[default]
    Build,
    /// Waiting for the machine lock.
    LockWait,
    /// `cargo metadata` to find the target directory.
    CargoMetadata,
    /// SHA-256 of an executable the run launches.
    ExecutableHash,
    /// One run of a Criterion bench executable, including its fixtures.
    BenchExecutable,
    /// The targeted 50-sample rerun of a near-budget Criterion case.
    NearBudgetRepeat,
    /// One probe process launch, including its setup.
    ProbeLaunch,
    /// The fixed hash control before or after a producer or launch.
    Control,
    /// Load, pressure and thermal readings.
    Conditions,
    /// Hashing the tracked sources and reading the measurement identity.
    ContextHash,
    /// Reading measurement output and deciding rows.
    Analysis,
    /// Writing an artifact.
    ArtifactWrite,
    /// Writing a provenance sidecar or run manifest.
    Provenance,
    /// Opening the run store or writing a producer's rows to it, between
    /// producers and never inside a timed interval.
    StoreWrite,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseOutcome {
    Ok,
    Failed,
    TimedOut,
    /// The lens stopped a probe launch once a finished repetition was over
    /// its budget by the factor the project declares: a decided failure.
    StoppedDecidedFailure,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct PhaseSpan {
    pub kind: PhaseKind,
    pub label: String,
    /// Monotonic seconds from the start of the invocation.
    pub started_seconds: f64,
    /// Wall time including children.
    pub elapsed_seconds: f64,
    /// Wall time less the children's wall time.
    pub exclusive_seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<PhaseOutcome>,
    /// The probe's shared fixture group, for a launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The archived stdout of a probe launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    /// The project's own targets Cargo reported, for a build.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cargo_targets: Vec<CargoTarget>,
    /// Dependency artifacts Cargo reported, for a build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency_artifacts: Option<ArtifactCount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<PhaseSpan>,
}

/// One `compiler-artifact` message of a build.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
pub struct CargoTarget {
    pub name: String,
    pub kind: Vec<String>,
    /// Cargo's `fresh` flag: true when nothing had to be compiled.
    pub fresh: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
pub struct ArtifactCount {
    pub total: usize,
    pub fresh: usize,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
pub struct PhaseTotal {
    pub kind: PhaseKind,
    pub count: usize,
    pub exclusive_seconds: f64,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutableRole {
    /// A `cargo build --release` binary target.
    Probe,
    /// A `cargo bench --no-run` bench target.
    Bench,
}

/// The bytes the run launches: later results are keyed on them.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
pub struct ExecutableIdentity {
    pub role: ExecutableRole,
    pub target: String,
    pub path: String,
    pub sha256: String,
    pub length_bytes: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceStatus {
    Unchanged,
    /// The sources or measurement identity changed while the run measured:
    /// nothing it wrote is evidence.
    Changed,
}

/// The provenance context computed again at the end of the run and compared
/// with the one the run's evidence is bound to.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
pub struct SourceCheck {
    pub status: SourceStatus,
    /// Top-level context fields that differ, such as `source_fingerprint`.
    pub changed: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockMode {
    /// Builds and tests: several at once, never during a timing run.
    Shared,
    /// Timing: alone on the machine.
    Exclusive,
}

/// The machine lock the run took, or the one it ran under.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
pub struct MachineLockRecord {
    pub path: String,
    /// The lock the run was started under, which it then did not take
    /// again; absent when the run took the lock itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited: Option<LockMode>,
    /// Who holds the inherited lock: `SPLENS_MACHINE_LOCK` or an ancestor
    /// process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_from: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreStatus {
    /// The run is writing its rows.
    Recording,
    /// Every row of the run is in the store, sealed.
    Written,
    /// A store write failed: the JSON files are complete, the store is not.
    Failed,
}

/// The run's rows in the run store. The JSON files stay the source of truth;
/// a failed store write changes no verdict but fails the run.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
pub struct StoreRecord {
    pub path: String,
    /// The run's id in the store, once its row exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub status: StoreStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
