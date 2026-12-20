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
}

#[derive(Debug, Parser)]
struct RunsArgs {
    #[arg(long, default_value_t = 20)]
    limit: u32,
}

pub(crate) fn run(args: DbArgs) -> Result<()> {
    let configured = match &args.config {
        Some(path) => LensConfig::load(Some(path))?.database,
        None => None,
    };
    let path = super::resolve(args.database.as_deref(), configured.as_deref())?;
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
    }
    Ok(())
}

fn print_runs(store: &Store, limit: u32) -> Result<()> {
    let (names, rows) = store.query(&format!(
        "SELECT run_id, project, selection, purpose, provenance, status, started, \
         round(elapsed_seconds, 2) AS seconds, substr(revision, 1, 10) AS revision, \
         selected_cases || '/' || inventory_cases AS selected \
         FROM run_overview ORDER BY started DESC, run_id DESC LIMIT {limit}"
    ))?;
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
