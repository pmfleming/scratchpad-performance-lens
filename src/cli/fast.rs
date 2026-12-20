//! `splens measure promises --fast`: a fast screen of the promise cases.
//!
//! One build. References resolved before anything is timed. Pass 1 takes
//! every selected case once under the fast protocol; a producer whose
//! first pass was noisy (its hash control moved more than 1.10, or more
//! than a quarter of its cases fell outside on one side) is repeated once
//! after the machine is quiet again, and only the replacement is scored.
//! Passes 2 and 3 repeat only the cases with an unexpected coordinate
//! (their fixture groups and indivisible producers come along, unscored).
//! Then a focused normal-protocol check of what is left changed,
//! unresolved or newly failing, as a linked child run. The run writes only
//! `runs/<run-id>/`; it is never promise evidence.
mod check;
mod pass;
pub(super) mod preview;
#[cfg(test)]
mod tests;

use super::run_report::RunReport;
use super::{plan, run_store, MeasureArgs, MeasureOptions, ProducerSpec};
use crate::artifacts::fast_screen::FastScreen;
use crate::artifacts::measure_run::{LockMode, StoreStatus};
use crate::artifacts::selection_plan::SelectionRequest;
use crate::config::LensConfig;
use crate::fast::band::Floors;
use crate::fast::observe::Observation;
use crate::fast::outcome::Outcome;
use crate::fast::resolve::{self, Scope};

use crate::machine_lock::MeasureLock;
use crate::store::writer::{Planned, RunWriter};
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// The fast-screen flags of `measure` and `plan`.
#[derive(Clone, Debug, Default, clap::Args)]
pub(crate) struct FastArgs {
    /// A fast screen: every selected case once, compared with a frozen
    /// reference; only unexpected cases are repeated (two agreeing decide,
    /// a third breaks a tie), then a focused normal check of what is left.
    /// Never promise evidence.
    #[arg(long)]
    pub(crate) fast: bool,
    /// With --fast: print the focused full check's command instead of running it.
    #[arg(long, requires = "fast")]
    pub(crate) screen_only: bool,
    /// With --fast: the full check takes the whole closure of every promise
    /// owning a flagged case, not only the flagged cases.
    #[arg(long, requires = "fast")]
    pub(crate) escalate_promises: bool,
    /// With --fast: a band floor, `criterion=1.15` or `probe=1.20` (repeatable;
    /// overrides the manifest's `fast_band_floors`).
    #[arg(long = "band-floor", value_name = "KIND=FACTOR", requires = "fast")]
    pub(crate) band_floors: Vec<String>,
    /// Seconds to wait for a quiet machine before a timed producer (exit 3 after).
    #[arg(long, default_value_t = 900)]
    pub(crate) quiet_wait: u64,
}

/// The tools a fast screen takes.
const TOOLS: [&str; 6] = [
    "promises",
    "slowspots",
    "frame-metrics",
    "search-workflows",
    "capacity",
    "resources",
];

/// Producers a fast screen runs: those that measure (the reviews and the
/// `search` reader of Criterion results are left out: they make promise
/// verdicts, or repeat `slowspots`'s rows).
fn measuring(producer: &ProducerSpec) -> bool {
    !matches!(
        producer.tool,
        "search" | "speed-report" | "performance-review"
    )
}

/// Refuses what a fast screen cannot take, before anything is built:
/// `--require-full` (exit 4), and flags of the normal protocol (exit 2).
fn refuse(args: &MeasureArgs) -> Result<()> {
    if args.require_full {
        return Err(crate::fast::refuse_full());
    }
    let usage = |message: &str| Err(crate::selection::usage(message));
    if !TOOLS.contains(&args.tool.as_str()) {
        return usage("--fast screens promises, frames or one measuring producer (slowspots, frame-metrics, search-workflows, capacity, resources)");
    }
    if args.skip_bench || args.fail_on_slow || args.index_only || !args.scenarios.is_empty() {
        return usage("--fast takes selection flags only (no --skip-bench, --fail-on-slow, --index-only or --scenario)");
    }
    let minimum = std::env::var("SPLENS_MIN_INDEPENDENT_LAUNCHES").ok();
    if minimum.as_deref().is_some_and(|value| value != "1") {
        return usage(
            "--fast takes one launch per scenario; unset SPLENS_MIN_INDEPENDENT_LAUNCHES",
        );
    }
    Ok(())
}

/// Everything decided before anything is built.
pub(super) struct Prepared {
    pub(super) config: LensConfig,
    pub(super) tool: String,
    pub(super) project: crate::selection::Project,
    pub(super) selected: crate::selection::Selected,
    pub(super) producers: Vec<&'static ProducerSpec>,
    /// Every measured case and its definition.
    pub(super) definitions: BTreeMap<String, String>,
    pub(super) floors: Floors,
    pub(super) run_id: String,
    pub(super) directory: PathBuf,
}

fn options() -> MeasureOptions {
    MeasureOptions {
        skip_bench: false,
        fail_on_slow: false,
        index_only: false,
        scenarios: Vec::new(),
    }
}

fn prepare(args: &MeasureArgs) -> Result<Prepared> {
    refuse(args)?;
    let config = LensConfig::load(args.config.as_deref())?;
    let request = args.selection.request(&[]);
    let (project, _, selected) = plan::resolve(&args.tool, &config, &options(), &request)?;
    let floors = Floors::read(&project.manifest, &args.fast.band_floors)?;
    let all = super::selected_producers(&args.tool);
    let producers: Vec<&'static ProducerSpec> = selected
        .running
        .iter()
        .map(|index| all[*index])
        .filter(|producer| measuring(producer))
        .collect();
    let definitions = definitions(&project, &selected);
    let run_id = crate::store::writer::new_run_id(crate::provenance::timestamp());
    Ok(Prepared {
        directory: config.output_dir.join(super::scope::RUNS).join(&run_id),
        config,
        tool: args.tool.clone(),
        project,
        selected,
        producers,
        definitions,
        floors,
        run_id,
    })
}

/// Every case `selected` measures, with its definition (`case_def_id`).
pub(super) fn definitions(
    project: &crate::selection::Project,
    selected: &crate::selection::Selected,
) -> BTreeMap<String, String> {
    let measured = selected.resolution.measured();
    project
        .inventory
        .cases
        .iter()
        .filter(|case| measured.contains(case.case_id.as_str()))
        .map(|case| (case.case_id.clone(), case.id()))
        .collect()
}

/// `splens measure TOOL --fast`.
pub(super) fn measure(args: &MeasureArgs) -> Result<()> {
    let prepared = prepare(args)?;
    let selected = prepared.definitions.len();
    println!(
        "{}",
        crate::fast::report::headline(&prepared.tool, selected, args.fast.screen_only)
    );
    std::fs::create_dir_all(&prepared.directory)?;
    let mut report = RunReport::start(
        &prepared.directory,
        &format!("{} --fast", prepared.tool),
        &[],
    )?;
    let mut writer = open_store(args, &prepared, &mut report)?;
    let measured =
        crate::launch_log::with_log(|| screen(args, &prepared, &mut report, &mut writer));
    if let Err(error) = &measured {
        report.record_error(error);
    }
    report.set_store(writer.record(StoreStatus::Written));
    report.complete(measured.is_ok())?;
    let mut outcome = measured.unwrap_or_else(|error| Outcome::failed(&error));
    let artifact = check::finish(args, &prepared, &mut outcome)?;
    finish_store(&mut writer, &mut report, &outcome, &artifact)?;
    print!("{}", crate::fast::report::text(&artifact));
    println!("Run directory: {}", prepared.directory.display());
    println!("{}", artifact.last_line);
    crate::fast::exit(artifact.status.exit_code)
}

fn open_store(
    args: &MeasureArgs,
    prepared: &Prepared,
    report: &mut RunReport,
) -> Result<RunWriter> {
    let planned = Planned {
        run_id: prepared.run_id.clone(),
        kind: "partial",
        digest: Some(prepared.selected.plan.digest.clone()),
        dispositions: Some(prepared.selected.resolution.dispositions.clone()),
        parent_run_id: None,
    };
    let mut writer = run_store::open(
        run_store::Opening {
            database: args.database.as_deref(),
            config_file: args.config.as_deref(),
            config: &prepared.config,
            selection: &prepared.tool,
            selected: &prepared.producers,
            options: &options(),
            planned,
        },
        report,
    )?;
    let row = crate::fast::store::FastRunRow {
        run_id: prepared.run_id.clone(),
        tool: prepared.tool.clone(),
        selected: prepared.definitions.len() as i64,
        floors: prepared.floors.record(),
        seed: None,
        screen_only: args.fast.screen_only,
    };
    writer.rows("the fast run", |store, _| {
        crate::fast::store::begin(store, &row)
    });
    Ok(writer)
}

/// The screen: one build, the references, the passes.
fn screen(
    args: &MeasureArgs,
    prepared: &Prepared,
    report: &mut RunReport,
    writer: &mut RunWriter,
) -> Result<Outcome> {
    let mut lock = MeasureLock::new()?;
    report.machine_lock(lock.record())?;
    let root = &prepared.config.project_root;
    crate::builds::with_run_builds(root, || {
        crate::provenance::with_run_context(root, || {
            lock.hold(LockMode::Shared, "building")?;
            super::prebuild(&prepared.config, &prepared.producers, &options());
            let context = crate::provenance::context(root);
            lock.release();
            let mut runner = pass::Runner {
                prepared,
                report,
                lock: &mut lock,
                quiet_wait: std::time::Duration::from_secs(args.fast.quiet_wait),
                cooled: false,
                outcome: Outcome::default(),
            };
            runner.run(&context, writer)?;
            let mut outcome = runner.outcome;
            let failures = super::check_sources(&prepared.config, &prepared.producers, report)?;
            outcome.problems.extend(failures);
            Ok(outcome)
        })
    })
}

/// Resolves the references, pinning what history gives now.
pub(super) fn references(
    prepared: &Prepared,
    context: &serde_json::Value,
    writer: &mut RunWriter,
    outcome: &mut Outcome,
) -> Result<(
    Option<String>,
    BTreeMap<String, crate::fast::reference::Reference>,
)> {
    let Some((_, machine)) = crate::store::record::environment_identity(context) else {
        outcome
            .notes
            .push("no measurement environment: every case is unreferenced".into());
        return Ok((None, BTreeMap::new()));
    };
    let Some(store) = writer.store() else {
        outcome
            .problems
            .push("the run store is not open: every case is unreferenced".into());
        return Ok((Some(machine), BTreeMap::new()));
    };
    let project_id = crate::store::project::identify(&prepared.config.project_root).project_id;
    let scope = Scope {
        project_id: &project_id,
        machine: &machine,
        manifest: &prepared.project.manifest,
        floors: prepared.floors,
    };
    let resolved = resolve::resolve(store, &scope, &prepared.definitions)?;
    outcome.pinned += resolved.new.len();
    outcome.notes.extend(resolved.notes);
    let new = resolved.new;
    writer.rows("pin references from history", |store, _| {
        crate::fast::reference::pin(store, &new).map(drop)
    });
    Ok((Some(machine), resolved.references))
}

/// Writes the screen's rows and files to the store and seals the run.
fn finish_store(
    writer: &mut RunWriter,
    report: &mut RunReport,
    outcome: &Outcome,
    artifact: &FastScreen,
) -> Result<()> {
    let directory = report
        .path()
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let (json, markdown) = crate::fast::outcome::write(&directory, artifact)?;
    writer.attach("fast-screen.json", &json);
    writer.attach("fast-screen.md", markdown.as_bytes());
    let observations = crate::fast::outcome::observation_rows(outcome, writer.run_id());
    writer.rows("the screen's observations and words", |store, run_id| {
        crate::fast::store::finish(store, &observations, &artifact.rows, run_id)?;
        match &artifact.factor_failures {
            Some(highlight) => crate::highlight::store(store, run_id, highlight),
            None => Ok(()),
        }
    });
    if writer.failure().is_none() {
        let bytes = std::fs::read(report.path())?;
        writer.finish(report.payload(), &bytes);
    }
    run_store::check(writer)
}

/// The selection request of exact cases.
pub(super) fn cases_request(cases: &BTreeSet<String>) -> SelectionRequest {
    SelectionRequest {
        cases: cases.iter().cloned().collect(),
        ..SelectionRequest::default()
    }
}

/// Observations of `cases` only.
pub(super) fn of_cases<'a>(
    pass: &'a [(String, Observation)],
    cases: &'a BTreeSet<String>,
) -> impl Iterator<Item = &'a (String, Observation)> {
    pass.iter().filter(|(_, o)| cases.contains(&o.case_id))
}
