//! Writing a run's rows. Every function runs inside the caller's
//! transaction; content rows are inserted once and never changed.
use super::host::Host;
use super::ingest::{self, CaseRows};
use super::inventory::Inventory;
use super::rows::{self, insert, Conflict};
use super::Store;
use crate::artifacts::measure_run::{
    ExecutableIdentity, MeasureRunArtifact, PhaseSpan, ProducerRun, SourceCheck,
};
use anyhow::Result;
use serde_json::Value;
use turso::Value as Sql;

/// Stores `bytes` once and returns their SHA-256.
pub(crate) fn blob(store: &Store, bytes: &[u8]) -> Result<String> {
    let sha256 = super::sha256_hex(bytes);
    store.execute(
        "INSERT INTO blob(sha256, length, bytes) VALUES(?1, ?2, ?3) ON CONFLICT(sha256) DO NOTHING",
        vec![
            Sql::Text(sha256.clone()),
            Sql::Integer(bytes.len() as i64),
            Sql::Blob(bytes.to_vec()),
        ],
    )?;
    Ok(sha256)
}

pub(crate) fn project(
    store: &Store,
    identity: &super::project::Identity,
    name: &str,
) -> Result<()> {
    let row = rows::Project {
        project_id: &identity.project_id,
        root_commit: identity.root_commit.as_deref(),
        relative_root: identity.relative_root.as_deref(),
        name,
        first_seen_path: &identity.path,
    };
    insert(store, "project", &row, Conflict::Keep).map(drop)
}

/// The source a provenance context names: revision, fingerprint and dirty
/// state. With only a revision (an import without sidecars) the fingerprint
/// stays unknown.
pub(crate) fn source(store: &Store, project_id: &str, context: &Value) -> Result<String> {
    let revision = context["revision"].as_str();
    let source_fingerprint = context["source_fingerprint"].as_str();
    let dirty_state = context["dirty_state"].as_str();
    let source_id = super::sha256_hex(
        serde_json::json!([project_id, revision, source_fingerprint, dirty_state])
            .to_string()
            .as_bytes(),
    );
    let row = rows::Source {
        source_id: &source_id,
        project_id,
        revision,
        source_fingerprint,
        dirty: dirty_state.map(|state| !state.is_empty()),
        dirty_state,
    };
    insert(store, "source", &row, Conflict::Keep)?;
    Ok(source_id)
}

/// The context fields that identify the measurement environment.
const ENVIRONMENT: [&str; 9] = [
    "measurement_environment",
    "host",
    "os",
    "arch",
    "cpu",
    "logical_cpus",
    "toolchain",
    "rustflags",
    "probe_environment",
];

/// The stable identity of a provenance context's environment, as text, and
/// its hash (the environment's id); `None` without an environment.
pub(crate) fn environment_identity(context: &Value) -> Option<(String, String)> {
    if context["measurement_environment"].is_null() {
        return None;
    }
    let identity: serde_json::Map<String, Value> = ENVIRONMENT
        .iter()
        .map(|field| ((*field).to_owned(), context[*field].clone()))
        .collect();
    let identity = Value::Object(identity).to_string();
    let env_id = super::sha256_hex(identity.as_bytes());
    Some((identity, env_id))
}

/// The stable environment a provenance context names; `None` without one.
pub(crate) fn environment(store: &Store, context: &Value) -> Result<Option<String>> {
    let Some((identity, env_id)) = environment_identity(context) else {
        return Ok(None);
    };
    let row = rows::Environment {
        env_id: &env_id,
        host: context["host"].as_str(),
        os: context["os"].as_str(),
        arch: context["arch"].as_str(),
        cpu: context["cpu"].as_str(),
        logical_cpus: context["logical_cpus"].as_i64(),
        toolchain: context["toolchain"].as_str(),
        identity: &identity,
    };
    insert(store, "environment", &row, Conflict::Keep)?;
    Ok(Some(env_id))
}

/// Stores an inventory once and returns its id.
pub(crate) fn inventory(store: &Store, inventory: &Inventory) -> Result<String> {
    let inventory_id = inventory.id();
    let row = rows::InventoryRow {
        inventory_id: &inventory_id,
        origin: inventory.origin,
        manifest_sha256: inventory.manifest_sha256.as_deref(),
        metadata_sha256: inventory.metadata_sha256.as_deref(),
        registry: &inventory.registry,
        case_count: inventory.cases.len(),
        promise_count: inventory.promises.len(),
    };
    if insert(store, "inventory", &row, Conflict::Keep)? == 0 {
        return Ok(inventory_id);
    }
    for case in &inventory.cases {
        let case_def_id = case.id();
        let definition = rows::CaseDefRow {
            case_def_id: &case_def_id,
            case_id: &case.case_id,
            kind: case.kind,
            tool: &case.tool,
            suite: case.suite.as_deref(),
            group_name: case.group.as_deref(),
            parameter: case.parameter.as_deref(),
            budget: case.budget,
            metric: case.metric.as_deref(),
            unit: case.unit.as_deref(),
            contract: case.contract.as_deref(),
            policy: &case.policy,
            definition: &case.definition,
        };
        insert(store, "case_def", &definition, Conflict::Keep)?;
        let member = rows::InventoryCase {
            inventory_id: &inventory_id,
            case_id: &case.case_id,
            case_def_id: &case_def_id,
        };
        insert(store, "inventory_case", &member, Conflict::Fail)?;
    }
    for promise in &inventory.promises {
        let link = rows::InventoryPromise {
            inventory_id: &inventory_id,
            promise_id: &promise.promise,
            case_id: &promise.case_id,
            role: &promise.role,
        };
        insert(store, "inventory_promise", &link, Conflict::Fail)?;
    }
    Ok(inventory_id)
}

/// A run as it starts.
#[derive(Clone, Debug)]
pub(crate) struct NewRun {
    pub(crate) run_id: String,
    pub(crate) project_id: String,
    pub(crate) source_id: Option<String>,
    pub(crate) env_id: Option<String>,
    pub(crate) inventory_id: Option<String>,
    pub(crate) command: String,
    pub(crate) arguments: Vec<String>,
    pub(crate) selection: String,
    pub(crate) purpose: &'static str,
    pub(crate) provenance: &'static str,
    pub(crate) import_id: Option<String>,
    pub(crate) host: Host,
    pub(crate) started_at: f64,
    /// `full` or `partial`, for a run that recorded its selection.
    pub(crate) kind: Option<&'static str>,
    pub(crate) plan_digest: Option<String>,
    /// The run that started this one (a fast screen's full check).
    pub(crate) parent_run_id: Option<String>,
}

pub(crate) fn run(store: &Store, run: &NewRun) -> Result<()> {
    let row = rows::Run {
        run_id: &run.run_id,
        project_id: &run.project_id,
        source_id: run.source_id.as_deref(),
        env_id: run.env_id.as_deref(),
        inventory_id: run.inventory_id.as_deref(),
        lens_version: env!("CARGO_PKG_VERSION"),
        lens_build: crate::provenance::lens_build(),
        command: &run.command,
        arguments: serde_json::to_string(&run.arguments)?,
        selection: &run.selection,
        purpose: run.purpose,
        provenance: run.provenance,
        import_id: run.import_id.as_deref(),
        host: run.host.name.as_deref(),
        pid: run.host.pid,
        boot_id: run.host.boot_id.as_deref(),
        process_start: run.host.process_start,
        started_at: run.started_at,
        status: "running",
        kind: run.kind,
        plan_digest: run.plan_digest.as_deref(),
        parent_run_id: run.parent_run_id.as_deref(),
    };
    insert(store, "run", &row, Conflict::Fail).map(drop)
}

/// Whether and why one inventory case is part of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Disposition {
    pub(crate) case_id: String,
    /// Measured: selected, or a control.
    pub(crate) selected: bool,
    /// Measured as a project-declared control, not because the request chose it.
    pub(crate) control: bool,
    pub(crate) reason: String,
    pub(crate) producer: Option<String>,
}

/// One row per inventory case: selected cases start `pending`, the others
/// `not_run`.
pub(crate) fn items(
    store: &Store,
    run_id: &str,
    inventory: &Inventory,
    dispositions: &[Disposition],
) -> Result<()> {
    for (case, disposition) in inventory.cases.iter().zip(dispositions) {
        let (chosen, state) = if disposition.selected {
            ("selected", "pending")
        } else {
            ("not_selected", "not_run")
        };
        let row = rows::RunItem {
            run_id,
            case_id: &case.case_id,
            case_def_id: &case.id(),
            disposition: chosen,
            reason: &disposition.reason,
            producer: disposition.producer.as_deref(),
            state,
            role: disposition.control.then_some("control"),
        };
        insert(store, "run_item", &row, Conflict::Fail)?;
    }
    Ok(())
}

/// Stores a file of the run whole; an artifact whose cases become rows, or
/// the review's outcomes, are ingested as well.
pub(crate) fn file(
    store: &Store,
    run_id: &str,
    name: &str,
    role: &str,
    bytes: &[u8],
) -> Result<()> {
    let sha256 = blob(store, bytes)?;
    let parsed: Option<Value> = name
        .ends_with(".json")
        .then(|| serde_json::from_slice(bytes).ok())
        .flatten();
    let schema_id = schema_id(name, parsed.as_ref());
    let row = rows::Artifact {
        run_id,
        name,
        role,
        sha256: &sha256,
        schema_id: schema_id.as_deref(),
        schema_version: parsed
            .as_ref()
            .and_then(|value| value["schema_version"].as_i64()),
    };
    insert(store, "artifact", &row, Conflict::Fail)?;
    let Some(parsed) = parsed.filter(|_| role == "artifact") else {
        return Ok(());
    };
    if name == "performance_review.json" {
        return outcomes(store, run_id, &parsed);
    }
    let known = store.texts(
        "SELECT case_id FROM run_item WHERE run_id = ?1",
        vec![Sql::Text(run_id.into())],
    )?;
    for case in ingest::cases(name, &parsed, &|id| known.iter().any(|known| known == id)) {
        case_result(store, run_id, name, &case)?;
    }
    Ok(())
}

fn schema_id(name: &str, parsed: Option<&Value>) -> Option<String> {
    let parsed = parsed?;
    parsed["schema"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| (name == "measure_run.json").then(|| "measure_run".to_owned()))
}

pub(crate) fn case_result(
    store: &Store,
    run_id: &str,
    artifact: &str,
    case: &CaseRows,
) -> Result<()> {
    let row = rows::CaseResult {
        run_id,
        artifact,
        case_id: &case.case_id,
        inventory_case: case.inventory_case.as_deref(),
        measurement_status: case.measurement_status.as_deref(),
        budget_status: case.budget_status.as_deref(),
        sample_count: case.sample_count,
    };
    insert(store, "case_result", &row, Conflict::Fail)?;
    for (metric, value, unit) in &case.summaries {
        let summary = rows::Summary {
            run_id,
            artifact,
            case_id: &case.case_id,
            metric,
            value: *value,
            unit: *unit,
        };
        insert(store, "summary", &summary, Conflict::Fail)?;
    }
    samples(store, run_id, artifact, &case.case_id, &case.samples)
}

/// Inserts the samples of one case, numbered from 0.
pub(crate) fn samples(
    store: &Store,
    run_id: &str,
    artifact: &str,
    case_id: &str,
    samples: &[ingest::SampleRow],
) -> Result<()> {
    for (ordinal, sample) in (0_i64..).zip(samples) {
        let row = rows::Sample {
            run_id,
            artifact,
            case_id,
            ordinal,
            step: sample.step,
            repetition: sample.repetition,
            workload: sample.workload,
            workload_unit: sample.workload_unit.as_deref(),
            elapsed_ns: sample.elapsed_ns,
            iterations: sample.iterations,
            status: sample.status.as_deref(),
            pointer: &sample.pointer,
        };
        insert(store, "sample", &row, Conflict::Fail)?;
    }
    Ok(())
}

fn outcomes(store: &Store, run_id: &str, review: &Value) -> Result<()> {
    let (gates, promises) = ingest::outcomes(review);
    for gate in &gates {
        let row = rows::GateOutcome {
            run_id,
            kind: &gate.kind,
            gate_id: &gate.gate_id,
            verdict: gate.verdict.as_deref(),
            observation_status: gate.observation_status.as_deref(),
            budget: gate.budget.as_deref(),
        };
        insert(store, "gate_outcome", &row, Conflict::Fail)?;
    }
    for promise in &promises {
        let field = |name: &str| &promise.fields[name];
        let json = |name: &str| (!field(name).is_null()).then(|| field(name).to_string());
        let row = rows::PromiseOutcome {
            run_id,
            promise_id: &promise.promise_id,
            promise_health: field("promise_health").as_str(),
            coverage_status: field("coverage_status").as_str(),
            coverage_score: field("coverage_score").as_f64(),
            budget_misses: field("budget_misses").as_i64(),
            ceilings_reached: field("ceilings_reached").as_i64(),
            scale_failures: field("scale_failures").as_i64(),
            max_latency_ms: field("max_latency_ms").as_f64(),
            peak_working_set_bytes: field("peak_working_set_bytes").as_f64(),
            scale_checks: json("scale_checks"),
            gaps: json("gaps"),
        };
        insert(store, "promise_outcome", &row, Conflict::Fail)?;
    }
    Ok(())
}

/// Machine conditions and quality a provenance sidecar recorded around the
/// producer that wrote `artifact`.
pub(crate) fn conditions(
    store: &Store,
    run_id: &str,
    artifact: &str,
    sidecar: &Value,
) -> Result<()> {
    for boundary in ["before", "after"] {
        let row = rows::Condition {
            run_id,
            scope: "producer",
            subject: artifact,
            boundary,
            conditions: sidecar["conditions"][boundary].to_string(),
            control: None,
            quality: (boundary == "after").then(|| sidecar["measurement_quality"].to_string()),
        };
        insert(store, "condition", &row, Conflict::Keep)?;
    }
    Ok(())
}

/// One producer row of the run record.
pub(crate) fn producer(
    store: &Store,
    run_id: &str,
    ordinal: usize,
    producer: &ProducerRun,
) -> Result<()> {
    let row = rows::ProducerRow {
        run_id,
        ordinal,
        tool: &producer.tool,
        artifact: &producer.artifact,
        status: enum_name(&producer.status),
        started_at: producer.started_at,
        elapsed_seconds: producer.elapsed_seconds,
        unattributed_seconds: producer.unattributed_seconds,
        error: producer.error.as_deref(),
        criterion_cache_requested: producer.criterion_cache_requested,
        requested_scenarios: producer
            .requested_scenarios
            .as_ref()
            .map(|scenarios| serde_json::json!(scenarios).to_string()),
    };
    insert(store, "producer_run", &row, Conflict::Fail).map(drop)
}

/// Inserts `spans` and their children flattened, numbered from `next`;
/// returns the next free ordinal.
pub(crate) fn phases(
    store: &Store,
    run_id: &str,
    producer: Option<&str>,
    spans: &[PhaseSpan],
    next: i64,
) -> Result<i64> {
    let mut next = next;
    for span in spans {
        next = phase(store, run_id, producer, span, None, next)?;
    }
    Ok(next)
}

fn phase(
    store: &Store,
    run_id: &str,
    producer: Option<&str>,
    span: &PhaseSpan,
    parent_ordinal: Option<i64>,
    ordinal: i64,
) -> Result<i64> {
    let detail = (!span.cargo_targets.is_empty() || span.dependency_artifacts.is_some()).then(|| {
        serde_json::json!({"cargo_targets": span.cargo_targets, "dependency_artifacts": span.dependency_artifacts})
            .to_string()
    });
    let row = rows::Phase {
        run_id,
        ordinal,
        parent_ordinal,
        producer,
        kind: enum_name(&span.kind),
        label: &span.label,
        started_seconds: span.started_seconds,
        elapsed_seconds: span.elapsed_seconds,
        exclusive_seconds: span.exclusive_seconds,
        outcome: span.outcome.as_ref().map(enum_name),
        group_name: span.group.as_deref(),
        log: span.log.as_deref(),
        detail,
    };
    insert(store, "run_phase", &row, Conflict::Fail)?;
    let mut next = ordinal + 1;
    for child in &span.children {
        next = phase(store, run_id, producer, child, Some(ordinal), next)?;
    }
    Ok(next)
}

/// The serialised name of one of the run record's enums.
fn enum_name(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The executables a run built, and from which source.
pub(crate) fn executables(
    store: &Store,
    run_id: &str,
    source_id: Option<&str>,
    built: &[ExecutableIdentity],
) -> Result<()> {
    for executable in built {
        let row = rows::Executable {
            sha256: &executable.sha256,
            length: executable.length_bytes,
            target: &executable.target,
            kind: enum_name(&executable.role),
        };
        insert(store, "executable", &row, Conflict::Keep)?;
        let build = rows::ExecutableBuild {
            run_id,
            sha256: &executable.sha256,
            source_id,
            path: &executable.path,
        };
        insert(store, "executable_build", &build, Conflict::Keep)?;
    }
    Ok(())
}

/// Every producer row and run-level span of a finished run record.
pub(crate) fn run_record(
    store: &Store,
    run_id: &str,
    record: &MeasureRunArtifact,
    next: i64,
) -> Result<i64> {
    for (ordinal, row) in record.producers.iter().enumerate() {
        producer(store, run_id, ordinal, row)?;
    }
    phases(store, run_id, None, &record.phases, next)
}

/// Selected cases reported by a case result become `reported`; selected
/// cases of a producer that finished without reporting them `not_reported`.
pub(crate) fn settle_items(store: &Store, run_id: &str, producer: &str) -> Result<()> {
    store
        .execute(
            "UPDATE run_item SET state = CASE WHEN EXISTS(SELECT 1 FROM case_result c WHERE c.run_id = run_item.run_id \
             AND c.inventory_case = run_item.case_id) THEN 'reported' ELSE 'not_reported' END \
             WHERE run_id = ?1 AND producer = ?2 AND disposition = 'selected'",
            vec![Sql::Text(run_id.into()), Sql::Text(producer.into())],
        )
        .map(drop)
}

/// How a run ended.
#[derive(Clone, Debug, Default)]
pub(crate) struct Ending {
    pub(crate) status: &'static str,
    pub(crate) ended_at: Option<f64>,
    pub(crate) error: Option<String>,
    pub(crate) source_check: Option<SourceCheck>,
    pub(crate) store_seconds: Option<f64>,
}

/// Ends a running run and seals its rows; after this nothing of it changes.
pub(crate) fn finish(store: &Store, run_id: &str, ending: &Ending) -> Result<()> {
    let seal = super::seal::compute(store, run_id)?;
    let source_check = ending
        .source_check
        .as_ref()
        .map(|check| serde_json::json!(check).to_string());
    store
        .execute(
            "UPDATE run SET status = ?2, ended_at = ?3, error = ?4, source_check = ?5, store_seconds = ?6, seal = ?7 \
             WHERE run_id = ?1 AND status = 'running'",
            vec![
                Sql::Text(run_id.into()),
                Sql::Text(ending.status.into()),
                super::real(ending.ended_at),
                super::text(ending.error.clone()),
                super::text(source_check),
                super::real(ending.store_seconds),
                Sql::Text(seal),
            ],
        )
        .map(drop)
}
