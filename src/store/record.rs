//! Writing a run's rows. Every function runs inside the caller's
//! transaction; content rows are inserted once and never changed.
use super::host::Host;
use super::ingest::{self, CaseRows};
use super::inventory::Inventory;
use super::{real, text, Store};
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
    store.execute(
        "INSERT INTO project(project_id, root_commit, relative_root, name, first_seen_path) \
         VALUES(?1, ?2, ?3, ?4, ?5) ON CONFLICT(project_id) DO NOTHING",
        vec![
            Sql::Text(identity.project_id.clone()),
            text(identity.root_commit.clone()),
            text(identity.relative_root.clone()),
            Sql::Text(name.into()),
            Sql::Text(identity.path.clone()),
        ],
    )?;
    Ok(())
}

/// The source a provenance context names: revision, fingerprint and dirty
/// state. With only a revision (an import without sidecars) the fingerprint
/// stays unknown.
pub(crate) fn source(store: &Store, project_id: &str, context: &Value) -> Result<String> {
    let revision = context["revision"].as_str();
    let fingerprint = context["source_fingerprint"].as_str();
    let dirty_state = context["dirty_state"].as_str();
    let source_id = super::sha256_hex(
        serde_json::json!([project_id, revision, fingerprint, dirty_state])
            .to_string()
            .as_bytes(),
    );
    store.execute(
        "INSERT INTO source(source_id, project_id, revision, source_fingerprint, dirty, dirty_state) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(source_id) DO NOTHING",
        vec![
            Sql::Text(source_id.clone()),
            Sql::Text(project_id.into()),
            text(revision),
            text(fingerprint),
            dirty_state.map_or(Sql::Null, |state| Sql::Integer(i64::from(!state.is_empty()))),
            text(dirty_state),
        ],
    )?;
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

/// The stable environment a provenance context names; `None` without one.
pub(crate) fn environment(store: &Store, context: &Value) -> Result<Option<String>> {
    if context["measurement_environment"].is_null() {
        return Ok(None);
    }
    let identity: serde_json::Map<String, Value> = ENVIRONMENT
        .iter()
        .map(|field| ((*field).to_owned(), context[*field].clone()))
        .collect();
    let identity = Value::Object(identity).to_string();
    let env_id = super::sha256_hex(identity.as_bytes());
    store.execute(
        "INSERT INTO environment(env_id, host, os, arch, cpu, logical_cpus, toolchain, identity) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT(env_id) DO NOTHING",
        vec![
            Sql::Text(env_id.clone()),
            text(context["host"].as_str()),
            text(context["os"].as_str()),
            text(context["arch"].as_str()),
            text(context["cpu"].as_str()),
            context["logical_cpus"]
                .as_i64()
                .map_or(Sql::Null, Sql::Integer),
            text(context["toolchain"].as_str()),
            Sql::Text(identity),
        ],
    )?;
    Ok(Some(env_id))
}

/// Stores an inventory once and returns its id.
pub(crate) fn inventory(store: &Store, inventory: &Inventory) -> Result<String> {
    let inventory_id = inventory.id();
    let inserted = store.execute(
        "INSERT INTO inventory(inventory_id, origin, manifest_sha256, metadata_sha256, registry, case_count, promise_count) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(inventory_id) DO NOTHING",
        vec![
            Sql::Text(inventory_id.clone()),
            Sql::Text(inventory.origin.into()),
            text(inventory.manifest_sha256.clone()),
            text(inventory.metadata_sha256.clone()),
            Sql::Text(inventory.registry.clone()),
            Sql::Integer(inventory.cases.len() as i64),
            Sql::Integer(inventory.promises.len() as i64),
        ],
    )?;
    if inserted == 0 {
        return Ok(inventory_id);
    }
    for case in &inventory.cases {
        case_def(store, case)?;
        store.execute(
            "INSERT INTO inventory_case(inventory_id, case_id, case_def_id) VALUES(?1, ?2, ?3)",
            vec![
                Sql::Text(inventory_id.clone()),
                Sql::Text(case.case_id.clone()),
                Sql::Text(case.id()),
            ],
        )?;
    }
    for promise in &inventory.promises {
        store.execute(
            "INSERT INTO inventory_promise(inventory_id, promise_id, case_id, role) VALUES(?1, ?2, ?3, ?4)",
            vec![
                Sql::Text(inventory_id.clone()),
                Sql::Text(promise.promise.clone()),
                Sql::Text(promise.case_id.clone()),
                Sql::Text(promise.role.clone()),
            ],
        )?;
    }
    Ok(inventory_id)
}

fn case_def(store: &Store, case: &super::inventory::CaseDef) -> Result<()> {
    store.execute(
        "INSERT INTO case_def(case_def_id, case_id, kind, tool, suite, group_name, parameter, budget, metric, unit, \
         contract, policy, definition) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
         ON CONFLICT(case_def_id) DO NOTHING",
        vec![
            Sql::Text(case.id()),
            Sql::Text(case.case_id.clone()),
            Sql::Text(case.kind.into()),
            Sql::Text(case.tool.clone()),
            text(case.suite.clone()),
            text(case.group.clone()),
            text(case.parameter.clone()),
            real(case.budget),
            text(case.metric.clone()),
            text(case.unit.clone()),
            text(case.contract.clone()),
            Sql::Text(case.policy.clone()),
            Sql::Text(case.definition.clone()),
        ],
    )?;
    Ok(())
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
}

pub(crate) fn run(store: &Store, run: &NewRun) -> Result<()> {
    store.execute(
        "INSERT INTO run(run_id, project_id, source_id, env_id, inventory_id, lens_version, lens_build, command, \
         arguments, selection, purpose, provenance, import_id, host, pid, boot_id, process_start, started_at, status) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, 'running')",
        vec![
            Sql::Text(run.run_id.clone()),
            Sql::Text(run.project_id.clone()),
            text(run.source_id.clone()),
            text(run.env_id.clone()),
            text(run.inventory_id.clone()),
            Sql::Text(env!("CARGO_PKG_VERSION").into()),
            text(crate::provenance::lens_build()),
            Sql::Text(run.command.clone()),
            Sql::Text(serde_json::to_string(&run.arguments)?),
            Sql::Text(run.selection.clone()),
            Sql::Text(run.purpose.into()),
            Sql::Text(run.provenance.into()),
            text(run.import_id.clone()),
            text(run.host.name.clone()),
            Sql::Integer(run.host.pid),
            text(run.host.boot_id.clone()),
            run.host.process_start.map_or(Sql::Null, Sql::Integer),
            Sql::Real(run.started_at),
        ],
    )?;
    Ok(())
}

/// Whether and why one inventory case is part of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Disposition {
    pub(crate) case_id: String,
    pub(crate) selected: bool,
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
        store.execute(
            "INSERT INTO run_item(run_id, case_id, case_def_id, disposition, reason, producer, state) \
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            vec![
                Sql::Text(run_id.into()),
                Sql::Text(case.case_id.clone()),
                Sql::Text(case.id()),
                Sql::Text(if disposition.selected { "selected" } else { "not_selected" }.into()),
                Sql::Text(disposition.reason.clone()),
                text(disposition.producer.clone()),
                Sql::Text(if disposition.selected { "pending" } else { "not_run" }.into()),
            ],
        )?;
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
    let schema = parsed.as_ref().map(|value| &value["schema_version"]);
    store.execute(
        "INSERT INTO artifact(run_id, name, role, sha256, schema_id, schema_version) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        vec![
            Sql::Text(run_id.into()),
            Sql::Text(name.into()),
            Sql::Text(role.into()),
            Sql::Text(sha256),
            text(schema_id(name, parsed.as_ref())),
            schema.and_then(Value::as_i64).map_or(Sql::Null, Sql::Integer),
        ],
    )?;
    let Some(parsed) = parsed.filter(|_| role == "artifact") else {
        return Ok(());
    };
    if name == "performance_review.json" {
        return outcomes(store, run_id, &parsed);
    }
    let known = known_cases(store, run_id)?;
    for case in ingest::cases(name, &parsed, &|id| known.contains(id)) {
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

fn known_cases(store: &Store, run_id: &str) -> Result<std::collections::BTreeSet<String>> {
    Ok(store
        .rows(
            "SELECT case_id FROM run_item WHERE run_id = ?1",
            vec![Sql::Text(run_id.into())],
        )?
        .into_iter()
        .filter_map(|row| row.first().and_then(Sql::as_text).cloned())
        .collect())
}

pub(crate) fn case_result(
    store: &Store,
    run_id: &str,
    artifact: &str,
    case: &CaseRows,
) -> Result<()> {
    let key = || {
        vec![
            Sql::Text(run_id.into()),
            Sql::Text(artifact.into()),
            Sql::Text(case.case_id.clone()),
        ]
    };
    let mut values = key();
    values.extend([
        text(case.inventory_case.clone()),
        text(case.measurement_status.clone()),
        text(case.budget_status.clone()),
        case.sample_count.map_or(Sql::Null, Sql::Integer),
    ]);
    store.execute(
        "INSERT INTO case_result(run_id, artifact, case_id, inventory_case, measurement_status, budget_status, sample_count) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        values,
    )?;
    for (metric, value, unit) in &case.summaries {
        let mut values = key();
        values.extend([Sql::Text(metric.clone()), Sql::Real(*value), text(*unit)]);
        store.execute(
            "INSERT INTO summary(run_id, artifact, case_id, metric, value, unit) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            values,
        )?;
    }
    samples(store, run_id, artifact, &case.case_id, &case.samples, 0)
}

/// Inserts samples of one case, numbered from `first`.
pub(crate) fn samples(
    store: &Store,
    run_id: &str,
    artifact: &str,
    case_id: &str,
    samples: &[ingest::SampleRow],
    first: i64,
) -> Result<()> {
    for (ordinal, sample) in (first..).zip(samples) {
        store.execute(
            "INSERT INTO sample(run_id, artifact, case_id, ordinal, step, repetition, workload, workload_unit, \
             elapsed_ns, iterations, status, pointer) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            vec![
                Sql::Text(run_id.into()),
                Sql::Text(artifact.into()),
                Sql::Text(case_id.into()),
                Sql::Integer(ordinal),
                sample.step.map_or(Sql::Null, Sql::Integer),
                sample.repetition.map_or(Sql::Null, Sql::Integer),
                real(sample.workload),
                text(sample.workload_unit.clone()),
                real(sample.elapsed_ns),
                real(sample.iterations),
                text(sample.status.clone()),
                Sql::Text(sample.pointer.clone()),
            ],
        )?;
    }
    Ok(())
}

fn outcomes(store: &Store, run_id: &str, review: &Value) -> Result<()> {
    let (gates, promises) = ingest::outcomes(review);
    for gate in gates {
        store.execute(
            "INSERT INTO gate_outcome(run_id, kind, gate_id, verdict, observation_status, budget) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            vec![
                Sql::Text(run_id.into()),
                Sql::Text(gate.kind),
                Sql::Text(gate.gate_id),
                text(gate.verdict),
                text(gate.observation_status),
                text(gate.budget),
            ],
        )?;
    }
    for promise in promises {
        let field = |name: &str| promise.fields[name].clone();
        let json = |name: &str| (!field(name).is_null()).then(|| field(name).to_string());
        store.execute(
            "INSERT INTO promise_outcome(run_id, promise_id, promise_health, coverage_status, coverage_score, \
             budget_misses, ceilings_reached, scale_failures, max_latency_ms, peak_working_set_bytes, scale_checks, gaps) \
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            vec![
                Sql::Text(run_id.into()),
                Sql::Text(promise.promise_id.clone()),
                text(field("promise_health").as_str()),
                text(field("coverage_status").as_str()),
                real(field("coverage_score").as_f64()),
                field("budget_misses").as_i64().map_or(Sql::Null, Sql::Integer),
                field("ceilings_reached").as_i64().map_or(Sql::Null, Sql::Integer),
                field("scale_failures").as_i64().map_or(Sql::Null, Sql::Integer),
                real(field("max_latency_ms").as_f64()),
                real(field("peak_working_set_bytes").as_f64()),
                text(json("scale_checks")),
                text(json("gaps")),
            ],
        )?;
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
        let quality = (boundary == "after").then(|| sidecar["measurement_quality"].to_string());
        store.execute(
            "INSERT INTO condition(run_id, scope, subject, boundary, conditions, control, quality) \
             VALUES(?1, 'producer', ?2, ?3, ?4, NULL, ?5) ON CONFLICT DO NOTHING",
            vec![
                Sql::Text(run_id.into()),
                Sql::Text(artifact.into()),
                Sql::Text(boundary.into()),
                Sql::Text(sidecar["conditions"][boundary].to_string()),
                text(quality),
            ],
        )?;
    }
    Ok(())
}

/// One producer row of the run record.
pub(crate) fn producer(
    store: &Store,
    run_id: &str,
    ordinal: usize,
    row: &ProducerRun,
) -> Result<()> {
    store.execute(
        "INSERT INTO producer_run(run_id, ordinal, tool, artifact, status, started_at, elapsed_seconds, \
         unattributed_seconds, error, criterion_cache_requested, requested_scenarios) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        vec![
            Sql::Text(run_id.into()),
            Sql::Integer(ordinal as i64),
            Sql::Text(row.tool.clone()),
            Sql::Text(row.artifact.clone()),
            Sql::Text(enum_name(&row.status)),
            real(row.started_at),
            real(row.elapsed_seconds),
            real(row.unattributed_seconds),
            text(row.error.clone()),
            row.criterion_cache_requested
                .map_or(Sql::Null, |flag| Sql::Integer(i64::from(flag))),
            text(
                row.requested_scenarios
                    .as_ref()
                    .map(|scenarios| serde_json::json!(scenarios).to_string()),
            ),
        ],
    )?;
    Ok(())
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
    parent: Option<i64>,
    ordinal: i64,
) -> Result<i64> {
    let detail = (!span.cargo_targets.is_empty() || span.dependency_artifacts.is_some()).then(|| {
        serde_json::json!({"cargo_targets": span.cargo_targets, "dependency_artifacts": span.dependency_artifacts})
            .to_string()
    });
    store.execute(
        "INSERT INTO run_phase(run_id, ordinal, parent_ordinal, producer, kind, label, started_seconds, \
         elapsed_seconds, exclusive_seconds, outcome, group_name, log, detail) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        vec![
            Sql::Text(run_id.into()),
            Sql::Integer(ordinal),
            parent.map_or(Sql::Null, Sql::Integer),
            text(producer),
            Sql::Text(enum_name(&span.kind)),
            Sql::Text(span.label.clone()),
            Sql::Real(span.started_seconds),
            Sql::Real(span.elapsed_seconds),
            Sql::Real(span.exclusive_seconds),
            text(span.outcome.as_ref().map(enum_name)),
            text(span.group.clone()),
            text(span.log.clone()),
            text(detail),
        ],
    )?;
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
        let kind = enum_name(&executable.role);
        store.execute(
            "INSERT INTO executable(sha256, length, target, kind) VALUES(?1, ?2, ?3, ?4) ON CONFLICT(sha256) DO NOTHING",
            vec![
                Sql::Text(executable.sha256.clone()),
                Sql::Integer(executable.length_bytes as i64),
                Sql::Text(executable.target.clone()),
                Sql::Text(kind),
            ],
        )?;
        store.execute(
            "INSERT INTO executable_build(run_id, sha256, source_id, path) VALUES(?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
            vec![
                Sql::Text(run_id.into()),
                Sql::Text(executable.sha256.clone()),
                text(source_id),
                Sql::Text(executable.path.clone()),
            ],
        )?;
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
    store.execute(
        "UPDATE run_item SET state = CASE WHEN EXISTS(SELECT 1 FROM case_result c WHERE c.run_id = run_item.run_id \
         AND c.inventory_case = run_item.case_id) THEN 'reported' ELSE 'not_reported' END \
         WHERE run_id = ?1 AND producer = ?2 AND disposition = 'selected'",
        vec![Sql::Text(run_id.into()), Sql::Text(producer.into())],
    )?;
    Ok(())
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
    store.execute(
        "UPDATE run SET status = ?2, ended_at = ?3, error = ?4, source_check = ?5, store_seconds = ?6, seal = ?7 \
         WHERE run_id = ?1 AND status = 'running'",
        vec![
            Sql::Text(run_id.into()),
            Sql::Text(ending.status.into()),
            real(ending.ended_at),
            text(ending.error.clone()),
            text(
                ending
                    .source_check
                    .as_ref()
                    .map(|check| serde_json::json!(check).to_string()),
            ),
            real(ending.store_seconds),
            Sql::Text(seal),
        ],
    )?;
    Ok(())
}
