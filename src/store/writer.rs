//! The dual write: a `measure` run's rows go to the run store as well as to
//! the JSON files it has always written.
//!
//! The store is opened and the run's row inserted before anything is
//! measured, so a blocked open costs nothing measured. Each producer's rows
//! (its spans, launches and their output, the files it wrote, their cases,
//! summaries and samples) go in one short transaction after it ends and
//! after the machine lock is released, never while anything is timed. A
//! failed store write never fails silently and never changes a verdict: the
//! run stops writing to the store, keeps writing its JSON, says so in
//! `measure_run.json` and exits nonzero.
use super::inventory::Inventory;
use super::launch::{self, Launch};
use super::record::{self, Ending, NewRun};
use super::selection::Used;
use super::{host::Host, Store};
use crate::artifacts::measure_run::{
    ExecutableIdentity, MeasureRunArtifact, PhaseKind, RunStatus, StoreRecord, StoreStatus,
};
use crate::config::LensConfig;
use crate::launch_log::LaunchRecord;
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;
use turso::Value as Sql;

/// What a run is, as it starts.
pub(crate) struct Start<'a> {
    pub(crate) config: &'a LensConfig,
    pub(crate) database: PathBuf,
    pub(crate) arguments: Vec<String>,
    pub(crate) selection: &'a str,
    pub(crate) used: Vec<Used>,
    pub(crate) scenarios: &'a [String],
    pub(crate) started_at: f64,
    /// The run's id and resolved selection, when the run resolved one.
    pub(crate) planned: Option<Planned>,
}

/// A run's id and selection as resolved before it measures.
pub(crate) struct Planned {
    pub(crate) run_id: String,
    pub(crate) kind: &'static str,
    /// The plan's digest and dispositions; none without an inventory.
    pub(crate) digest: Option<String>,
    pub(crate) dispositions: Option<Vec<super::record::Disposition>>,
    /// The run that started this one (a fast screen's full check).
    pub(crate) parent_run_id: Option<String>,
}

/// What the writer has written so far.
#[derive(Default)]
struct State {
    run_id: String,
    project_root: PathBuf,
    project_id: String,
    output_dir: PathBuf,
    source_bound: bool,
    source_id: Option<String>,
    producers: Vec<usize>,
    executables: usize,
    next_phase: i64,
    next_launch: i64,
    /// Every file stored, by name, with the hash stored.
    files: BTreeMap<String, String>,
    seconds: f64,
    /// The run's row is in the store.
    inserted: bool,
}

/// One run's writer.
pub(crate) struct RunWriter {
    store: Option<Store>,
    path: PathBuf,
    state: State,
    failure: Option<String>,
}

impl RunWriter {
    /// Opens the store and inserts the run's row and its inventory's items.
    /// Never fails: a failure is recorded and the run goes on without the
    /// store.
    pub(crate) fn open(start: Start<'_>) -> Self {
        let host = Host::current();
        let mut writer = Self {
            store: None,
            path: start.database.clone(),
            state: State {
                run_id: start.planned.as_ref().map_or_else(
                    || run_id(start.started_at, host.pid),
                    |planned| planned.run_id.clone(),
                ),
                project_root: start.config.project_root.clone(),
                output_dir: start.config.output_dir.clone(),
                ..State::default()
            },
            failure: None,
        };
        let opened = Instant::now();
        let span = crate::phases::start(PhaseKind::StoreWrite, "open the run store");
        match Store::open(&start.database) {
            Ok(store) => writer.store = Some(store),
            Err(error) => writer.fail(&error),
        }
        drop(span);
        writer.state.seconds += opened.elapsed().as_secs_f64();
        let inventory = super::inventory::read("read_at_run_start", &|path| {
            std::fs::read(start.config.project_root.join(path)).ok()
        })
        .ok();
        writer.attempt("insert the run", |store, state| {
            start_run(store, state, &start, &host, inventory.as_ref())
        });
        writer.state.inserted = writer.store.is_some();
        writer
    }

    /// The run's store as `measure_run.json` records it.
    pub(crate) fn record(&self, status: StoreStatus) -> StoreRecord {
        StoreRecord {
            path: self.path.display().to_string(),
            run_id: self.state.inserted.then(|| self.state.run_id.clone()),
            status: if self.failure.is_some() {
                StoreStatus::Failed
            } else {
                status
            },
            error: self.failure.clone(),
        }
    }

    pub(crate) fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Writes producer `ordinal`'s rows once it has ended.
    pub(crate) fn producer(&mut self, ordinal: usize, run: &MeasureRunArtifact) {
        let launches = crate::launch_log::take();
        let Some(row) = run.producers.get(ordinal) else {
            return;
        };
        let label = format!("producer {}", row.tool);
        self.attempt(&label, |store, state| {
            bind_source(store, state)?;
            executables(store, state, &run.executables)?;
            record::producer(store, &state.run_id, ordinal, row)?;
            state.producers.push(ordinal);
            state.next_phase = record::phases(
                store,
                &state.run_id,
                Some(&row.tool),
                &row.phases,
                state.next_phase,
            )?;
            launches_of(store, state, &row.tool, &launches, &run.executables)?;
            files(store, state, &row.tool, &row.artifact)?;
            criterion_samples(store, state, &row.artifact)?;
            record::settle_items(store, &state.run_id, &row.tool)?;
            fault(&format!("inside:{}", row.tool));
            Ok(())
        });
        fault(&format!("after:{}", row.tool));
    }

    /// Writes what remains of the finished run record `run` (whose file
    /// holds `bytes`) and seals the run.
    /// Stores a file the run wrote outside its producers (a partial run's
    /// outcomes) whole.
    pub(crate) fn attach(&mut self, name: &str, bytes: &[u8]) {
        self.attempt("store a run file", |store, state| {
            record::file(store, &state.run_id, name, "artifact", bytes)
        });
    }

    pub(crate) fn finish(&mut self, run: &MeasureRunArtifact, bytes: &[u8]) {
        let began = Instant::now();
        let seconds = self.state.seconds;
        self.attempt("finish the run", |store, state| {
            bind_source(store, state)?;
            executables(store, state, &run.executables)?;
            for (ordinal, row) in run.producers.iter().enumerate() {
                if !state.producers.contains(&ordinal) {
                    record::producer(store, &state.run_id, ordinal, row)?;
                }
            }
            record::phases(store, &state.run_id, None, &run.phases, state.next_phase)?;
            refresh_files(store, state)?;
            record::file(
                store,
                &state.run_id,
                "measure_run.json",
                "run_record",
                bytes,
            )?;
            let status = match run.status {
                RunStatus::Completed => "completed",
                _ => "failed",
            };
            record::finish(
                store,
                &state.run_id,
                &Ending {
                    status,
                    ended_at: run.elapsed_seconds.map(|elapsed| run.started_at + elapsed),
                    error: run.error.clone(),
                    source_check: run.source_check.clone(),
                    store_seconds: Some(seconds + began.elapsed().as_secs_f64()),
                },
            )
        });
        self.store = None;
    }

    /// The store, while writing to it has not failed: for reading.
    pub(crate) fn store(&self) -> Option<&Store> {
        self.store.as_ref()
    }

    /// The run's id in the store.
    pub(crate) fn run_id(&self) -> &str {
        &self.state.run_id
    }

    /// Writes rows of the run other than a producer's (a fast screen's), in
    /// one transaction, as every other write: a failure stops all writing.
    pub(crate) fn rows(&mut self, label: &str, work: impl FnOnce(&Store, &str) -> Result<()>) {
        self.attempt(label, |store, state| work(store, &state.run_id));
    }

    /// Runs `work` in one transaction unless the store already failed; a
    /// failure is kept and ends all further writing.
    fn attempt(&mut self, label: &str, work: impl FnOnce(&Store, &mut State) -> Result<()>) {
        let Some(store) = &self.store else {
            return;
        };
        let began = Instant::now();
        let span = crate::phases::start(PhaseKind::StoreWrite, label.to_owned());
        let result = store.transaction(|store| work(store, &mut self.state));
        drop(span);
        self.state.seconds += began.elapsed().as_secs_f64();
        if let Err(error) = result {
            self.fail(&error.context(format!("{label} in the run store")));
        }
    }

    fn fail(&mut self, error: &anyhow::Error) {
        let message = format!("{error:#}");
        eprintln!(
            "splens: the run store {} was not written: {message}; the JSON files are still written, and the run will fail",
            self.path.display()
        );
        self.failure = Some(message);
        self.store = None;
    }
}

/// A new run's id: when it started and which process runs it.
pub(crate) fn new_run_id(started_at: f64) -> String {
    run_id(started_at, i64::from(std::process::id()))
}

/// `2026-12-20T13:15:00.123456789Z-12345`: when and by which process.
fn run_id(started_at: f64, pid: i64) -> String {
    let nanos = (started_at * 1e9) as i128;
    let when = time::OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .ok()
        .and_then(|time| {
            time.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| format!("{started_at:.9}"));
    format!("{when}-{pid}")
}

fn start_run(
    store: &Store,
    state: &mut State,
    start: &Start<'_>,
    host: &Host,
    inventory: Option<&Inventory>,
) -> Result<()> {
    let identity = super::project::identify(&start.config.project_root);
    state.project_id = identity.project_id.clone();
    record::project(store, &identity, &start.config.project_name)?;
    let inventory_id = inventory
        .map(|inventory| record::inventory(store, inventory))
        .transpose()?;
    record::run(
        store,
        &NewRun {
            run_id: state.run_id.clone(),
            project_id: identity.project_id,
            source_id: None,
            env_id: None,
            inventory_id,
            command: "measure".into(),
            arguments: start.arguments.clone(),
            selection: start.selection.to_owned(),
            purpose: "measure",
            provenance: "recorded",
            import_id: None,
            host: host.clone(),
            started_at: start.started_at,
            kind: start.planned.as_ref().map(|planned| planned.kind),
            plan_digest: start
                .planned
                .as_ref()
                .and_then(|planned| planned.digest.clone()),
            parent_run_id: start
                .planned
                .as_ref()
                .and_then(|planned| planned.parent_run_id.clone()),
        },
    )?;
    if let Some(inventory) = inventory {
        let planned = start
            .planned
            .as_ref()
            .and_then(|planned| planned.dispositions.clone());
        let dispositions = planned.unwrap_or_else(|| {
            super::selection::dispositions(inventory, &start.used, start.scenarios)
        });
        record::items(store, &state.run_id, inventory, &dispositions)?;
    }
    Ok(())
}

/// Fills in the run's source and environment once its context exists:
/// it is computed after the run's builds.
fn bind_source(store: &Store, state: &mut State) -> Result<()> {
    if state.source_bound {
        return Ok(());
    }
    state.source_bound = true;
    let context = crate::provenance::context(&state.project_root);
    let source_id = record::source(store, &state.project_id, &context)?;
    let env_id = record::environment(store, &context)?;
    store.execute(
        "UPDATE run SET source_id = ?2, env_id = ?3 WHERE run_id = ?1 AND status = 'running'",
        vec![
            Sql::Text(state.run_id.clone()),
            Sql::Text(source_id.clone()),
            super::text(env_id),
        ],
    )?;
    state.source_id = Some(source_id);
    Ok(())
}

fn executables(store: &Store, state: &mut State, built: &[ExecutableIdentity]) -> Result<()> {
    let new = built.get(state.executables..).unwrap_or_default();
    record::executables(store, &state.run_id, state.source_id.as_deref(), new)?;
    state.executables = built.len();
    Ok(())
}

fn launches_of(
    store: &Store,
    state: &mut State,
    producer: &str,
    launches: &[LaunchRecord],
    built: &[ExecutableIdentity],
) -> Result<()> {
    for record in launches {
        let path = record.executable.display().to_string();
        let row = Launch {
            producer: Some(producer.to_owned()),
            kind: record.kind,
            executable_sha256: built
                .iter()
                .find(|identity| identity.path == path)
                .map(|identity| identity.sha256.clone()),
            executable_path: path,
            arguments: Some(record.arguments.clone()),
            group: record.group.clone(),
            started_at: Some(record.started_at),
            elapsed_seconds: Some(record.elapsed_seconds),
            exit_code: record.exit_code.map(i64::from),
            timed_out: Some(record.timed_out),
            stopped: record.stopped.map(str::to_owned),
            output_path: record
                .output
                .as_ref()
                .map(|path| path.display().to_string()),
            stderr_path: record
                .stderr
                .as_ref()
                .map(|path| path.display().to_string()),
        };
        let output = record
            .output
            .as_ref()
            .and_then(|path| std::fs::read(path).ok());
        let stderr = record
            .stderr
            .as_ref()
            .and_then(|path| std::fs::read(path).ok());
        launch::insert_launch(
            store,
            &state.run_id,
            state.next_launch,
            &row,
            output.as_deref(),
            stderr.as_deref(),
        )?;
        state.next_launch += 1;
    }
    Ok(())
}

/// The files a producer wrote: its artifact, the artifact's sidecar, and
/// for the review its Markdown outcomes.
fn files(store: &Store, state: &mut State, tool: &str, artifact: &str) -> Result<()> {
    let sidecar = format!("{artifact}.provenance.json");
    let mut names = vec![
        (artifact.to_owned(), "artifact"),
        (sidecar.clone(), "sidecar"),
    ];
    if tool == "performance-review" {
        names.push(("promise-outcomes.md".into(), "artifact"));
    }
    for (name, role) in names {
        let Ok(bytes) = std::fs::read(state.output_dir.join(&name)) else {
            continue;
        };
        record::file(store, &state.run_id, &name, role, &bytes)?;
        state.files.insert(name.clone(), super::sha256_hex(&bytes));
        if role == "sidecar" {
            let meta: serde_json::Value = serde_json::from_slice(&bytes).context("sidecar")?;
            record::conditions(store, &state.run_id, artifact, &meta)?;
        }
    }
    Ok(())
}

/// Criterion's batches behind each Criterion case the artifact reports.
fn criterion_samples(store: &Store, state: &State, artifact: &str) -> Result<()> {
    let cases = store.texts(
        "SELECT case_id FROM case_result WHERE run_id = ?1 AND artifact = ?2 AND inventory_case LIKE 'criterion/%'",
        vec![Sql::Text(state.run_id.clone()), Sql::Text(artifact.into())],
    )?;
    if cases.is_empty() {
        return Ok(());
    }
    let directory = crate::producers::criterion_dir(&state.project_root);
    for case in &cases {
        let relative = format!("{case}/new/sample.json");
        let Some(sample) = std::fs::read(directory.join(&relative))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        else {
            continue;
        };
        let samples = super::ingest::criterion_samples(&sample, &format!("criterion/{relative}"));
        record::samples(store, &state.run_id, artifact, case, &samples)?;
        store.execute(
            "UPDATE case_result SET sample_count = ?4 WHERE run_id = ?1 AND artifact = ?2 AND case_id = ?3",
            vec![
                Sql::Text(state.run_id.clone()),
                Sql::Text(artifact.into()),
                Sql::Text(case.clone()),
                Sql::Integer(samples.len() as i64),
            ],
        )?;
    }
    Ok(())
}

/// Files rewritten after they were stored (a sidecar the end-of-run source
/// check withdrew) are stored again as they now are.
fn refresh_files(store: &Store, state: &mut State) -> Result<()> {
    for (name, stored) in state.files.iter_mut() {
        let Ok(bytes) = std::fs::read(state.output_dir.join(name)) else {
            continue;
        };
        let now = super::sha256_hex(&bytes);
        if now == *stored {
            continue;
        }
        record::blob(store, &bytes)?;
        store.execute(
            "UPDATE artifact SET sha256 = ?3 WHERE run_id = ?1 AND name = ?2",
            vec![
                Sql::Text(state.run_id.clone()),
                Sql::Text(name.clone()),
                Sql::Text(now.clone()),
            ],
        )?;
        *stored = now;
    }
    Ok(())
}

fn fault(point: &str) {
    stop_at("SPLENS_TEST_STORE_FAULT", point);
}

/// A test's way to stop the process at a named point, as a crash would:
/// when the environment variable `variable` names `point`.
#[cfg(test)]
pub(crate) fn stop_at(variable: &str, point: &str) {
    if std::env::var(variable).is_ok_and(|wanted| wanted == point) {
        std::process::exit(86);
    }
}

#[cfg(not(test))]
pub(crate) fn stop_at(_variable: &str, _point: &str) {}

#[cfg(test)]
mod tests;
