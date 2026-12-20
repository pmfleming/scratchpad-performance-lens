//! `splens db import`: an existing result directory into the store, losing
//! nothing and borrowing nothing.
//!
//! Every file is stored whole with its hash. A directory's run record
//! (`measure_run.json`) defines one invocation; an artifact is bound to it
//! only when the record lists its producer and, where a provenance sidecar
//! survives, the sidecar agrees (fingerprint and start time). Everything
//! else stays an unbound fragment with the reason. Nothing is re-stamped:
//! times come from the files. A second import of the same content adds
//! nothing.
use super::inventory::Inventory;
use super::launch::{self, Launch};
use super::record::{self, Ending, NewRun};
use super::selection::{Producer, Used};
use super::{host::Host, Store};
use crate::artifacts::measure_run::{MeasureRunArtifact, RunStatus};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use turso::Value as Sql;

mod plan;
mod probes;
use plan::{Disposition, Plan};
use probes::ProbeLaunch;

/// What to import.
pub(crate) struct Request<'a> {
    pub(crate) directory: PathBuf,
    pub(crate) purpose: &'static str,
    pub(crate) revision: Option<String>,
    pub(crate) note: Option<String>,
    pub(crate) project_root: PathBuf,
    pub(crate) project_name: String,
    /// The directory of archived probe output (`target/splens-probes`).
    pub(crate) probe_logs: Option<PathBuf>,
    /// Whose launches to take from it, when no sidecar names the pid.
    pub(crate) probe_pid: Option<i64>,
    pub(crate) producers: &'a [Producer],
    /// The import command as typed.
    pub(crate) command: Vec<String>,
}

/// What an import did.
#[derive(Debug)]
pub(crate) enum Outcome {
    Imported {
        import_id: String,
        run_id: Option<String>,
        account: Value,
    },
    AlreadyImported {
        import_id: String,
        runs: Vec<String>,
    },
}

/// One file read, by its path relative to what it was read from.
#[derive(Clone, Debug)]
pub(crate) struct File {
    pub(crate) path: String,
    pub(crate) bytes: Vec<u8>,
    pub(crate) sha256: String,
}

impl File {
    pub(crate) fn new(path: String, bytes: Vec<u8>) -> Self {
        let sha256 = super::sha256_hex(&bytes);
        Self {
            path,
            bytes,
            sha256,
        }
    }
}

/// Imports `request.directory` into `store`.
pub(crate) fn import(store: &Store, request: &Request<'_>) -> Result<Outcome> {
    let (files, skipped) = read_directory(&request.directory)?;
    let mut plan = plan::plan(&files, skipped, request)?;
    plan.assert_pid(request.probe_pid)?;
    let launches = match (&request.probe_logs, plan.pid) {
        (Some(directory), Some(pid)) => probes::read(directory, pid)?,
        _ => Vec::new(),
    };
    let import_id = import_id(&files, &launches);
    if let Some(runs) = already_imported(store, &import_id)? {
        return Ok(Outcome::AlreadyImported { import_id, runs });
    }
    let run_id = plan
        .record
        .is_some()
        .then(|| format!("import-{}", &import_id[..16]));
    let inventory = reconstruct_inventory(&request.project_root, request.revision.as_deref());
    plan.place_launches(&launches, request.producers);
    let account = plan.account(run_id.as_deref(), &inventory, &request.command);
    store.transaction(|store| {
        batch(store, request, &import_id, &account)?;
        if let (Some(run_id), Some(record)) = (&run_id, &plan.record) {
            let written = Written {
                run_id,
                import_id: &import_id,
                plan: &plan,
                inventory: inventory.as_ref().ok(),
            };
            written.run(store, request, record, &files, &launches)?;
        }
        files_of(
            store,
            &import_id,
            run_id.as_deref(),
            &plan,
            &files,
            &launches,
        )?;
        Ok(Outcome::Imported {
            import_id: import_id.clone(),
            run_id: run_id.clone(),
            account: account.clone(),
        })
    })
}

fn already_imported(store: &Store, import_id: &str) -> Result<Option<Vec<String>>> {
    let known = store.integer(
        "SELECT COUNT(*) FROM import_batch WHERE import_id = ?1",
        vec![Sql::Text(import_id.into())],
    )?;
    if known == 0 {
        return Ok(None);
    }
    let runs = store
        .rows(
            "SELECT run_id FROM run WHERE import_id = ?1",
            vec![Sql::Text(import_id.into())],
        )?
        .into_iter()
        .filter_map(|row| row.first().and_then(Sql::as_text).cloned())
        .collect();
    Ok(Some(runs))
}

/// Files read, and files left out with why.
type Listing = (Vec<File>, Vec<(String, String)>);

/// Every file under `directory`, sorted by path, and the database files
/// left out with why.
fn read_directory(directory: &Path) -> Result<Listing> {
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    for entry in walkdir::WalkDir::new(directory).sort_by_file_name() {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .strip_prefix(directory)?
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = std::fs::read(entry.path())
            .with_context(|| format!("reading {}", entry.path().display()))?;
        match not_performance_data(&path, &bytes) {
            Some(reason) => skipped.push((path, reason.to_owned())),
            None => files.push(File::new(path, bytes)),
        }
    }
    if files.is_empty() {
        bail!("{} holds no result files to import", directory.display());
    }
    Ok((files, skipped))
}

/// Database files are another tool's state, never performance results.
fn not_performance_data(path: &str, bytes: &[u8]) -> Option<&'static str> {
    let database_suffix = [
        ".db", ".db-wal", ".db-shm", ".db-tshm", ".db.lock", ".db-log",
    ]
    .iter()
    .any(|suffix| path.ends_with(suffix));
    (database_suffix || bytes.starts_with(b"SQLite format 3\0"))
        .then_some("a database file (such as the quality lens's lens.db), not performance data")
}

/// The hash of everything an import reads: the same content is the same
/// import, whatever it is called.
fn import_id(files: &[File], launches: &[ProbeLaunch]) -> String {
    let mut listing: Vec<(&str, &str)> = files
        .iter()
        .chain(launches.iter().flat_map(ProbeLaunch::files))
        .map(|file| (file.path.as_str(), file.sha256.as_str()))
        .collect();
    listing.sort_unstable();
    super::sha256_hex(json!(listing).to_string().as_bytes())
}

/// The inventory at `revision`, read from the project's Git history.
fn reconstruct_inventory(
    root: &Path,
    revision: Option<&str>,
) -> std::result::Result<Inventory, String> {
    let revision = revision.ok_or("no --revision given")?;
    let read = |path: &str| {
        crate::process::bytes(
            std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["show", &format!("{revision}:{path}")]),
        )
    };
    super::inventory::read("reconstructed_at_import", &read).map_err(|error| {
        format!(
            "the manifest at {revision} could not be read from {}: {error:#}",
            root.display()
        )
    })
}

fn batch(store: &Store, request: &Request<'_>, import_id: &str, account: &Value) -> Result<()> {
    store.execute(
        "INSERT INTO import_batch(import_id, directory, purpose, revision, note, imported_at, lens_version, account) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        vec![
            Sql::Text(import_id.into()),
            Sql::Text(request.directory.display().to_string()),
            Sql::Text(request.purpose.into()),
            super::text(request.revision.clone()),
            super::text(request.note.clone()),
            Sql::Real(crate::provenance::timestamp()),
            Sql::Text(env!("CARGO_PKG_VERSION").into()),
            Sql::Text(account.to_string()),
        ],
    )?;
    let identity = super::project::identify(&request.project_root);
    record::project(store, &identity, &request.project_name)
}

/// The rows of the one run an import found.
struct Written<'a> {
    run_id: &'a str,
    import_id: &'a str,
    plan: &'a Plan,
    inventory: Option<&'a Inventory>,
}

impl Written<'_> {
    fn run(
        &self,
        store: &Store,
        request: &Request<'_>,
        record: &MeasureRunArtifact,
        files: &[File],
        launches: &[ProbeLaunch],
    ) -> Result<()> {
        self.start(store, request, record)?;
        if let Some(inventory) = self.inventory {
            let used = used_producers(record, request.producers);
            let scenarios: Vec<String> = record
                .producers
                .iter()
                .flat_map(|row| row.requested_scenarios.clone().unwrap_or_default())
                .collect();
            let dispositions = super::selection::dispositions(inventory, &used, &scenarios);
            record::items(store, self.run_id, inventory, &dispositions)?;
        }
        self.files(store, files)?;
        record::run_record(store, self.run_id, record, 0)?;
        self.launches(store, launches)?;
        for row in &record.producers {
            record::settle_items(store, self.run_id, &row.tool)?;
        }
        record::finish(store, self.run_id, &ending(record))
    }

    fn start(
        &self,
        store: &Store,
        request: &Request<'_>,
        record: &MeasureRunArtifact,
    ) -> Result<()> {
        let project_id = super::project::identify(&request.project_root).project_id;
        let context = self
            .plan
            .context
            .clone()
            .unwrap_or_else(|| json!({"revision": request.revision}));
        let new = NewRun {
            run_id: self.run_id.to_owned(),
            source_id: Some(record::source(store, &project_id, &context)?),
            env_id: record::environment(store, &context)?,
            inventory_id: self
                .inventory
                .map(|inventory| record::inventory(store, inventory))
                .transpose()?,
            project_id,
            command: "measure".into(),
            arguments: Vec::new(),
            selection: record.selection.clone(),
            purpose: request.purpose,
            provenance: self.plan.provenance(),
            import_id: Some(self.import_id.to_owned()),
            host: Host {
                name: context["host"].as_str().map(str::to_owned),
                pid: self.plan.pid.unwrap_or(-1),
                boot_id: None,
                process_start: None,
            },
            started_at: record.started_at,
        };
        record::run(store, &new)
    }

    fn files(&self, store: &Store, files: &[File]) -> Result<()> {
        for file in files {
            let Some(role) = self.plan.role(&file.path) else {
                continue;
            };
            record::file(store, self.run_id, &file.path, role, &file.bytes)?;
            if role == "sidecar" {
                let artifact = file.path.trim_end_matches(".provenance.json");
                let sidecar: Value = serde_json::from_slice(&file.bytes)?;
                record::conditions(store, self.run_id, artifact, &sidecar)?;
            }
        }
        Ok(())
    }

    fn launches(&self, store: &Store, launches: &[ProbeLaunch]) -> Result<()> {
        for (ordinal, placed) in self.plan.launches.iter().enumerate() {
            let probe = &launches[placed.index];
            let row = Launch {
                producer: placed.producer.clone(),
                kind: "probe",
                executable_path: probe.probe.clone(),
                output_path: Some(probe.output.path.clone()),
                stderr_path: probe.stderr.as_ref().map(|file| file.path.clone()),
                started_at: Some(probe.started_at),
                ..Launch::default()
            };
            let stderr = probe.stderr.as_ref().map(|file| file.bytes.as_slice());
            launch::insert(
                store,
                self.run_id,
                ordinal as i64,
                &row,
                Some(&probe.output.bytes),
                stderr,
            )?;
        }
        Ok(())
    }
}

/// The producers a run record lists, as the store's selection knows them.
fn used_producers(record: &MeasureRunArtifact, producers: &[Producer]) -> Vec<Used> {
    let promise_run = record.selection == "promises";
    record
        .producers
        .iter()
        .filter_map(|row| {
            let mut producer = producers.iter().find(|p| p.tool == row.tool)?.clone();
            if promise_run {
                producer.only = super::selection::promise_scenarios(producer.tool);
            }
            Some(Used {
                producer,
                skip_bench: row.criterion_cache_requested == Some(true),
            })
        })
        .collect()
}

fn ending(record: &MeasureRunArtifact) -> Ending {
    let (status, error) = match record.status {
        RunStatus::Completed => ("completed", record.error.clone()),
        RunStatus::Failed => ("failed", record.error.clone()),
        RunStatus::Running => (
            "abandoned",
            Some("the run record still said running: the run was interrupted".into()),
        ),
    };
    Ending {
        status,
        ended_at: record
            .elapsed_seconds
            .map(|elapsed| record.started_at + elapsed),
        error,
        source_check: record.source_check.clone(),
        store_seconds: None,
    }
}

/// One `import_file` row per file read; fragments' bytes are stored too.
fn files_of(
    store: &Store,
    import_id: &str,
    run_id: Option<&str>,
    plan: &Plan,
    files: &[File],
    launches: &[ProbeLaunch],
) -> Result<()> {
    for file in files
        .iter()
        .chain(launches.iter().flat_map(ProbeLaunch::files))
    {
        let decision = plan.decision(&file.path);
        if decision.disposition == Disposition::Fragment {
            record::blob(store, &file.bytes)?;
        }
        let bound = decision.disposition != Disposition::Fragment;
        let reason = with_matches(store, &file.sha256, run_id, decision.reason)?;
        store.execute(
            "INSERT INTO import_file(import_id, path, sha256, length, disposition, run_id, reason) \
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            vec![
                Sql::Text(import_id.into()),
                Sql::Text(file.path.clone()),
                Sql::Text(file.sha256.clone()),
                Sql::Integer(file.bytes.len() as i64),
                Sql::Text(decision.disposition.name().into()),
                super::text(run_id.filter(|_| bound)),
                Sql::Text(reason),
            ],
        )?;
    }
    for (path, reason) in &plan.skipped {
        store.execute(
            "INSERT INTO import_file(import_id, path, sha256, length, disposition, run_id, reason) \
             VALUES(?1, ?2, NULL, 0, 'skipped', NULL, ?3)",
            vec![
                Sql::Text(import_id.into()),
                Sql::Text(path.clone()),
                Sql::Text(reason.clone()),
            ],
        )?;
    }
    Ok(())
}

/// `reason`, plus the other runs that already hold the same bytes: a match
/// is noted, never used to bind.
fn with_matches(
    store: &Store,
    sha256: &str,
    run_id: Option<&str>,
    reason: String,
) -> Result<String> {
    let matches: Vec<String> = store
        .rows(
            "SELECT run_id || ':' || name FROM artifact WHERE sha256 = ?1 AND run_id IS NOT ?2 \
             ORDER BY run_id, name",
            vec![Sql::Text(sha256.into()), super::text(run_id)],
        )?
        .into_iter()
        .filter_map(|row| row.first().and_then(Sql::as_text).cloned())
        .collect();
    Ok(if matches.is_empty() {
        reason
    } else {
        format!("{reason}; byte-identical to {}", matches.join(", "))
    })
}

#[cfg(test)]
mod tests;
