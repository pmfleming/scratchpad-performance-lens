//! The store's rows as typed structs: field names are column names, and one
//! generic [`insert`] writes any of them.
use super::Store;
use anyhow::{Context, Result};
use serde::Serialize;
use turso::Value as Sql;

/// What an insert does with a row whose key exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Conflict {
    /// Refuse it: the key must be new.
    Fail,
    /// Keep the stored row: content-addressed rows are written once.
    Keep,
}

/// Inserts `row` into `table`; returns how many rows were inserted.
pub(crate) fn insert(
    store: &Store,
    table: &str,
    row: &impl Serialize,
    conflict: Conflict,
) -> Result<u64> {
    let serde_json::Value::Object(fields) =
        serde_json::to_value(row).with_context(|| format!("encoding a {table} row"))?
    else {
        anyhow::bail!("a {table} row must be a struct");
    };
    let columns: Vec<&str> = fields.keys().map(String::as_str).collect();
    let placeholders: Vec<String> = (1..=columns.len())
        .map(|index| format!("?{index}"))
        .collect();
    let keep = if conflict == Conflict::Keep {
        " ON CONFLICT DO NOTHING"
    } else {
        ""
    };
    let sql = format!(
        "INSERT INTO {table}({}) VALUES({}){keep}",
        columns.join(", "),
        placeholders.join(", ")
    );
    store.execute(&sql, fields.values().map(value).collect())
}

/// A JSON value as the column value it stands for: nested JSON is stored as
/// its text.
fn value(json: &serde_json::Value) -> Sql {
    match json {
        serde_json::Value::Null => Sql::Null,
        serde_json::Value::Bool(flag) => Sql::Integer(i64::from(*flag)),
        serde_json::Value::Number(number) => number
            .as_i64()
            .map(Sql::Integer)
            .or_else(|| {
                number
                    .as_f64()
                    .filter(|real| real.is_finite())
                    .map(Sql::Real)
            })
            .unwrap_or(Sql::Null),
        serde_json::Value::String(text) => Sql::Text(text.clone()),
        nested => Sql::Text(nested.to_string()),
    }
}

#[derive(Serialize)]
pub(crate) struct Project<'a> {
    pub(crate) project_id: &'a str,
    pub(crate) root_commit: Option<&'a str>,
    pub(crate) relative_root: Option<&'a str>,
    pub(crate) name: &'a str,
    pub(crate) first_seen_path: &'a str,
}

#[derive(Serialize)]
pub(crate) struct Source<'a> {
    pub(crate) source_id: &'a str,
    pub(crate) project_id: &'a str,
    pub(crate) revision: Option<&'a str>,
    pub(crate) source_fingerprint: Option<&'a str>,
    pub(crate) dirty: Option<bool>,
    pub(crate) dirty_state: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct Environment<'a> {
    pub(crate) env_id: &'a str,
    pub(crate) host: Option<&'a str>,
    pub(crate) os: Option<&'a str>,
    pub(crate) arch: Option<&'a str>,
    pub(crate) cpu: Option<&'a str>,
    pub(crate) logical_cpus: Option<i64>,
    pub(crate) toolchain: Option<&'a str>,
    pub(crate) identity: &'a str,
}

#[derive(Serialize)]
pub(crate) struct InventoryRow<'a> {
    pub(crate) inventory_id: &'a str,
    pub(crate) origin: &'a str,
    pub(crate) manifest_sha256: Option<&'a str>,
    pub(crate) metadata_sha256: Option<&'a str>,
    pub(crate) registry: &'a str,
    pub(crate) case_count: usize,
    pub(crate) promise_count: usize,
}

#[derive(Serialize)]
pub(crate) struct InventoryCase<'a> {
    pub(crate) inventory_id: &'a str,
    pub(crate) case_id: &'a str,
    pub(crate) case_def_id: &'a str,
}

#[derive(Serialize)]
pub(crate) struct InventoryPromise<'a> {
    pub(crate) inventory_id: &'a str,
    pub(crate) promise_id: &'a str,
    pub(crate) case_id: &'a str,
    pub(crate) role: &'a str,
}

#[derive(Serialize)]
pub(crate) struct CaseDefRow<'a> {
    pub(crate) case_def_id: &'a str,
    pub(crate) case_id: &'a str,
    pub(crate) kind: &'a str,
    pub(crate) tool: &'a str,
    pub(crate) suite: Option<&'a str>,
    pub(crate) group_name: Option<&'a str>,
    pub(crate) parameter: Option<&'a str>,
    pub(crate) budget: Option<f64>,
    pub(crate) metric: Option<&'a str>,
    pub(crate) unit: Option<&'a str>,
    pub(crate) contract: Option<&'a str>,
    pub(crate) policy: &'a str,
    pub(crate) definition: &'a str,
}

#[derive(Serialize)]
pub(crate) struct Run<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) project_id: &'a str,
    pub(crate) source_id: Option<&'a str>,
    pub(crate) env_id: Option<&'a str>,
    pub(crate) inventory_id: Option<&'a str>,
    pub(crate) lens_version: &'a str,
    pub(crate) lens_build: Option<&'a str>,
    pub(crate) command: &'a str,
    pub(crate) arguments: String,
    pub(crate) selection: &'a str,
    pub(crate) purpose: &'a str,
    pub(crate) provenance: &'a str,
    pub(crate) import_id: Option<&'a str>,
    pub(crate) host: Option<&'a str>,
    pub(crate) pid: i64,
    pub(crate) boot_id: Option<&'a str>,
    pub(crate) process_start: Option<i64>,
    pub(crate) started_at: f64,
    pub(crate) status: &'a str,
    /// `full` or `partial`, from the run's selection; imports leave it out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) kind: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) plan_digest: Option<&'a str>,
    /// The run that started this one (a fast screen's full check).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parent_run_id: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct RunItem<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) case_id: &'a str,
    pub(crate) case_def_id: &'a str,
    pub(crate) disposition: &'a str,
    pub(crate) reason: &'a str,
    pub(crate) producer: Option<&'a str>,
    pub(crate) state: &'a str,
    /// `control` for a case a partial run measures as a declared control.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) role: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct Artifact<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) name: &'a str,
    pub(crate) role: &'a str,
    pub(crate) sha256: &'a str,
    pub(crate) schema_id: Option<&'a str>,
    pub(crate) schema_version: Option<i64>,
}

#[derive(Serialize)]
pub(crate) struct CaseResult<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) artifact: &'a str,
    pub(crate) case_id: &'a str,
    pub(crate) inventory_case: Option<&'a str>,
    pub(crate) measurement_status: Option<&'a str>,
    pub(crate) budget_status: Option<&'a str>,
    pub(crate) sample_count: Option<i64>,
}

#[derive(Serialize)]
pub(crate) struct Summary<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) artifact: &'a str,
    pub(crate) case_id: &'a str,
    pub(crate) metric: &'a str,
    pub(crate) value: f64,
    pub(crate) unit: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct Sample<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) artifact: &'a str,
    pub(crate) case_id: &'a str,
    pub(crate) ordinal: i64,
    pub(crate) step: Option<i64>,
    pub(crate) repetition: Option<i64>,
    pub(crate) workload: Option<f64>,
    pub(crate) workload_unit: Option<&'a str>,
    pub(crate) elapsed_ns: Option<f64>,
    pub(crate) iterations: Option<f64>,
    pub(crate) status: Option<&'a str>,
    pub(crate) pointer: &'a str,
}

#[derive(Serialize)]
pub(crate) struct GateOutcome<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) kind: &'a str,
    pub(crate) gate_id: &'a str,
    pub(crate) verdict: Option<&'a str>,
    pub(crate) observation_status: Option<&'a str>,
    pub(crate) budget: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct PromiseOutcome<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) promise_id: &'a str,
    pub(crate) promise_health: Option<&'a str>,
    pub(crate) coverage_status: Option<&'a str>,
    pub(crate) coverage_score: Option<f64>,
    pub(crate) budget_misses: Option<i64>,
    pub(crate) ceilings_reached: Option<i64>,
    pub(crate) scale_failures: Option<i64>,
    pub(crate) max_latency_ms: Option<f64>,
    pub(crate) peak_working_set_bytes: Option<f64>,
    pub(crate) scale_checks: Option<String>,
    pub(crate) gaps: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct Condition<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) scope: &'a str,
    pub(crate) subject: &'a str,
    pub(crate) boundary: &'a str,
    pub(crate) conditions: String,
    pub(crate) control: Option<String>,
    pub(crate) quality: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct ProducerRow<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) ordinal: usize,
    pub(crate) tool: &'a str,
    pub(crate) artifact: &'a str,
    pub(crate) status: String,
    pub(crate) started_at: Option<f64>,
    pub(crate) elapsed_seconds: Option<f64>,
    pub(crate) unattributed_seconds: Option<f64>,
    pub(crate) error: Option<&'a str>,
    pub(crate) criterion_cache_requested: Option<bool>,
    pub(crate) requested_scenarios: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct Phase<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) ordinal: i64,
    pub(crate) parent_ordinal: Option<i64>,
    pub(crate) producer: Option<&'a str>,
    pub(crate) kind: String,
    pub(crate) label: &'a str,
    pub(crate) started_seconds: f64,
    pub(crate) elapsed_seconds: f64,
    pub(crate) exclusive_seconds: f64,
    pub(crate) outcome: Option<String>,
    pub(crate) group_name: Option<&'a str>,
    pub(crate) log: Option<&'a str>,
    pub(crate) detail: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct Executable<'a> {
    pub(crate) sha256: &'a str,
    pub(crate) length: u64,
    pub(crate) target: &'a str,
    pub(crate) kind: String,
}

#[derive(Serialize)]
pub(crate) struct ExecutableBuild<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) sha256: &'a str,
    pub(crate) source_id: Option<&'a str>,
    pub(crate) path: &'a str,
}

#[derive(Serialize)]
pub(crate) struct LaunchRow<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) ordinal: i64,
    pub(crate) producer: Option<&'a str>,
    pub(crate) kind: &'a str,
    pub(crate) executable_path: &'a str,
    pub(crate) executable_sha256: Option<&'a str>,
    pub(crate) arguments: String,
    pub(crate) group_name: Option<&'a str>,
    pub(crate) started_at: Option<f64>,
    pub(crate) elapsed_seconds: Option<f64>,
    pub(crate) exit_code: Option<i64>,
    pub(crate) timed_out: Option<bool>,
    pub(crate) output_path: Option<&'a str>,
    pub(crate) output_sha256: Option<String>,
    pub(crate) output_length: Option<usize>,
    pub(crate) output_ends_with_newline: Option<bool>,
    pub(crate) stderr_path: Option<&'a str>,
    pub(crate) stderr_sha256: Option<String>,
    /// `decided_failure` for a launch the lens stopped (step 3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) stopped: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct Event<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) launch: i64,
    pub(crate) ordinal: i64,
    pub(crate) event: Option<String>,
    pub(crate) scenario: Option<String>,
    pub(crate) line: &'a str,
}

#[derive(Serialize)]
pub(crate) struct ImportBatch<'a> {
    pub(crate) import_id: &'a str,
    pub(crate) directory: String,
    pub(crate) purpose: &'a str,
    pub(crate) revision: Option<&'a str>,
    pub(crate) note: Option<&'a str>,
    pub(crate) imported_at: f64,
    pub(crate) lens_version: &'a str,
    pub(crate) account: String,
}

#[derive(Serialize)]
pub(crate) struct ImportFile<'a> {
    pub(crate) import_id: &'a str,
    pub(crate) path: &'a str,
    pub(crate) sha256: Option<&'a str>,
    pub(crate) length: usize,
    pub(crate) disposition: &'a str,
    pub(crate) run_id: Option<&'a str>,
    pub(crate) reason: &'a str,
}
