//! A `measure` run's rows in the run store, beside its JSON files.
use super::run_report::RunReport;
use super::{MeasureOptions, ProducerSpec};
use crate::artifacts::measure_run::StoreStatus;
use crate::config::LensConfig;
use crate::store::selection::{promise_scenarios, Used};
use crate::store::writer::{Planned, RunWriter, Start};
use anyhow::{bail, Result};
use std::path::Path;

/// What the run store is opened with.
pub(super) struct Opening<'a> {
    pub(super) database: Option<&'a Path>,
    pub(super) config_file: Option<&'a Path>,
    pub(super) config: &'a LensConfig,
    pub(super) selection: &'a str,
    pub(super) selected: &'a [&'a ProducerSpec],
    pub(super) options: &'a MeasureOptions,
    pub(super) planned: Planned,
}

/// Opens the run store and inserts the run before anything is measured.
pub(super) fn open(opening: Opening<'_>, run_report: &mut RunReport) -> Result<RunWriter> {
    let Opening {
        database,
        config_file,
        config,
        selection,
        selected,
        options,
        planned,
    } = opening;
    let used = selected
        .iter()
        .map(|spec| {
            let mut producer = spec.for_store();
            if selection == "promises" {
                producer.only = promise_scenarios(producer.tool);
            }
            Used {
                producer,
                skip_bench: options.skip_bench,
            }
        })
        .collect();
    let writer = RunWriter::open(Start {
        config,
        database: crate::store::resolve(
            database,
            crate::config::database(config_file)?.as_deref(),
        )?,
        arguments: std::env::args().skip(1).collect(),
        selection,
        used,
        scenarios: &options.scenarios,
        started_at: run_report.payload().started_at,
        planned: Some(planned),
    });
    run_report.store(writer.record(StoreStatus::Recording))?;
    Ok(writer)
}

/// Completes the run record, writes what remains to the store and seals the
/// run there. A failed store write is recorded in `measure_run.json` and
/// fails the run; it changes no verdict.
pub(super) fn complete(
    run_report: &mut RunReport,
    writer: &mut RunWriter,
    success: bool,
) -> Result<()> {
    run_report.set_store(writer.record(StoreStatus::Written));
    run_report.complete(success)?;
    if writer.failure().is_none() {
        let bytes = std::fs::read(run_report.path())?;
        writer.finish(run_report.payload(), &bytes);
        if writer.failure().is_some() {
            run_report.store(writer.record(StoreStatus::Failed))?;
        }
    }
    Ok(())
}

/// The error a run whose store write failed ends with.
pub(super) fn check(writer: &RunWriter) -> Result<()> {
    if let Some(failure) = writer.failure() {
        bail!(
            "the run store {} was not written ({failure}); the JSON files are complete and every verdict stands",
            writer.path().display()
        );
    }
    Ok(())
}
