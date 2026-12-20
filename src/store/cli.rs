//! `splens db …`: the store's own commands.
use super::{check, Store};
use crate::config::LensConfig;
use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
pub(crate) struct DbArgs {
    /// The store to use [default: `database` in the config file, else
    /// $XDG_STATE_HOME/splens/perf.db].
    #[arg(long, global = true)]
    database: Option<PathBuf>,
    /// A config file whose `database` names the store.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: DbCommand,
}

#[derive(Debug, Subcommand)]
enum DbCommand {
    /// Print the store's path.
    Path,
    /// Create the store, or add the schema steps it lacks.
    Init,
    /// Describe the store: schema steps, runs, row counts.
    Info,
    /// Verify schema objects, finished runs' seals and stored bytes.
    Check,
    /// List runs, newest first.
    Runs(RunsArgs),
    /// Run one read-only SQL statement and print its rows, tab-separated.
    Query { sql: String },
    /// Import an existing result directory, losing nothing and borrowing nothing.
    Import(ImportArgs),
    /// Write a run's files, or everything an import read, back out byte for byte.
    Export(ExportArgs),
}

#[derive(Debug, Parser)]
struct ImportArgs {
    /// The result directory, such as a copy of target/analysis.
    directory: PathBuf,
    #[arg(long, value_parser = ["reference", "baseline", "history"])]
    purpose: String,
    /// The revision the results were measured at; the inventory is read from
    /// the project's Git history there.
    #[arg(long)]
    revision: Option<String>,
    #[arg(long)]
    note: Option<String>,
    /// Archived probe output (target/splens-probes) to take the run's launches from.
    #[arg(long)]
    probe_logs: Option<PathBuf>,
    /// The process whose launches to take, when no provenance sidecar names it.
    #[arg(long)]
    probe_pid: Option<i64>,
}

#[derive(Debug, Parser)]
struct ExportArgs {
    #[arg(long, conflicts_with = "import", required_unless_present = "import")]
    run: Option<String>,
    #[arg(long)]
    import: Option<String>,
    #[arg(long)]
    out: PathBuf,
}

#[derive(Debug, Parser)]
struct RunsArgs {
    #[arg(long, default_value_t = 20)]
    limit: u32,
}

pub(crate) fn run(args: DbArgs) -> Result<()> {
    let config = LensConfig::load(args.config.as_deref())?;
    let configured = args.config.as_ref().and(config.database.as_deref());
    let path = super::resolve(args.database.as_deref(), configured)?;
    match args.command {
        DbCommand::Path => println!("{}", path.display()),
        DbCommand::Init => {
            let store = Store::open(&path)?;
            println!(
                "{} is a splens store at schema step {}",
                path.display(),
                store.applied.last().map_or(0, |step| step.version)
            );
        }
        DbCommand::Info => {
            for line in check::info(&Store::open_existing(&path)?)? {
                println!("{line}");
            }
        }
        DbCommand::Check => {
            let store = Store::open_existing(&path)?;
            let problems = check::check(&store)?;
            if !problems.is_empty() {
                bail!(
                    "{} is not intact:\n- {}",
                    path.display(),
                    problems.join("\n- ")
                );
            }
            println!(
                "{} is intact: schema steps, finished runs' seals and stored bytes verified",
                path.display()
            );
        }
        DbCommand::Runs(runs) => print_runs(&Store::open_existing(&path)?, runs.limit)?,
        DbCommand::Query { sql } => print_query(&Store::open_existing(&path)?, &sql)?,
        DbCommand::Import(import) => import_directory(&Store::open(&path)?, &config, import)?,
        DbCommand::Export(export) => {
            let store = Store::open_existing(&path)?;
            let written = match (&export.run, &export.import) {
                (Some(run), _) => super::export::run(&store, run, &export.out)?,
                (None, Some(import)) => super::export::import(&store, import, &export.out)?,
                (None, None) => unreachable!("clap requires one"),
            };
            println!("wrote {} files to {}", written.len(), export.out.display());
        }
    }
    Ok(())
}

fn import_directory(store: &Store, config: &LensConfig, args: ImportArgs) -> Result<()> {
    let producers = crate::cli::store_producers();
    let request = super::import::Request {
        purpose: match args.purpose.as_str() {
            "reference" => "reference",
            "baseline" => "baseline",
            _ => "history",
        },
        directory: std::fs::canonicalize(&args.directory)?,
        revision: args.revision,
        note: args.note,
        project_root: config.project_root.clone(),
        project_name: config.project_name.clone(),
        probe_logs: args.probe_logs,
        probe_pid: args.probe_pid,
        producers: &producers,
        command: std::env::args().collect(),
    };
    match super::import::import(store, &request)? {
        super::import::Outcome::AlreadyImported { import_id, runs } => println!(
            "already imported as {import_id} (runs: {}); nothing added",
            runs.join(", ")
        ),
        super::import::Outcome::Imported {
            import_id,
            run_id,
            account,
        } => {
            match run_id {
                Some(run_id) => println!("imported {import_id} as run {run_id}"),
                None => println!("imported {import_id}: no run record, so fragments only"),
            }
            println!("{}", serde_json::to_string_pretty(&account)?);
        }
    }
    Ok(())
}

fn print_runs(store: &Store, limit: u32) -> Result<()> {
    print_query(
        store,
        &format!(
            "SELECT run_id, project, selection, purpose, provenance, status, started, \
         round(elapsed_seconds, 2) AS seconds, substr(revision, 1, 10) AS revision, \
         selected_cases || '/' || inventory_cases AS selected \
         FROM run_overview ORDER BY started DESC, run_id DESC LIMIT {limit}"
        ),
    )
}

fn print_query(store: &Store, sql: &str) -> Result<()> {
    let (names, rows) = store.query(sql)?;
    println!("{}", names.join("\t"));
    for row in rows {
        println!(
            "{}",
            row.iter()
                .map(check::display)
                .collect::<Vec<_>>()
                .join("\t")
        );
    }
    Ok(())
}
