//! Selection flags, `splens plan`, and the selection a `measure` run
//! resolves before it builds anything.
use super::{selected_producers, validate_measure_options, MeasureOptions, ProducerSpec};
use crate::artifacts::selection_plan::SelectionRequest;
use crate::config::LensConfig;
use crate::selection::{Project, Selected, ToolProducer};
use crate::store::selection::{promise_scenarios, Used};
use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;

/// Producers that report over the others' artifacts and measure nothing.
const REPORTS: [&str; 2] = ["speed-report", "performance-review"];

/// Which part of the inventory a run measures. Several values of one flag
/// are a union; different flags intersect.
#[derive(Clone, Debug, Default, clap::Args)]
pub(crate) struct SelectionArgs {
    /// A promise and every case its review reads (repeatable).
    #[arg(long = "promise", value_name = "ID")]
    promises: Vec<String>,
    /// A gate: `capacity_budgets/ID`, `resource_budgets/ID`,
    /// `probe_measurements/ID` or `criterion/GROUP` (repeatable).
    #[arg(long = "gate", value_name = "GATE")]
    gates: Vec<String>,
    /// Leave out a gate's cases (repeatable).
    #[arg(long = "exclude-gate", value_name = "GATE")]
    exclude_gates: Vec<String>,
    /// Cases carrying a tag the project declares (repeatable).
    #[arg(long = "tag", value_name = "TAG")]
    tags: Vec<String>,
    /// The cases one producer of the run measures (repeatable).
    #[arg(long = "tool", value_name = "TOOL")]
    tools: Vec<String>,
    /// The cases of one Criterion suite (repeatable).
    #[arg(long = "bench", value_name = "SUITE")]
    benches: Vec<String>,
    /// One exact case: its inventory id, a Criterion id `GROUP/PARAMETER`
    /// or a probe scenario id (repeatable; no patterns).
    #[arg(long = "case", value_name = "ID")]
    cases: Vec<String>,
    /// Development frame cases only (`frames`): the listed cases whose id
    /// matches a pattern (`*` any run of characters, `?` one; repeatable).
    #[arg(long = "case-glob", value_name = "PATTERN")]
    case_globs: Vec<String>,
    /// Measure everything the tool measures (the default, stated).
    #[arg(long, conflicts_with_all = ["promises", "gates", "exclude_gates", "tags", "tools", "benches", "cases", "case_globs"])]
    full: bool,
}

impl SelectionArgs {
    /// The selection of a `frames` run: `--bench`, `--case` and
    /// `--case-glob` only (a usage error otherwise).
    pub(crate) fn frames_request(&self) -> Result<crate::frames::select::Request> {
        let promise_only = [
            ("--promise", &self.promises),
            ("--gate", &self.gates),
            ("--exclude-gate", &self.exclude_gates),
            ("--tag", &self.tags),
            ("--tool", &self.tools),
        ];
        if let Some((flag, _)) = promise_only.iter().find(|(_, values)| !values.is_empty()) {
            return Err(crate::selection::usage(format!(
                "{flag} selects promise cases; development frame cases take --bench, --case and --case-glob"
            )));
        }
        Ok(crate::frames::select::Request {
            benches: self.benches.clone(),
            cases: self.cases.clone(),
            globs: self.case_globs.clone(),
        })
    }

    /// `--case-glob` is for development frame cases only.
    pub(crate) fn refuse_globs(&self) -> Result<()> {
        if self.case_globs.is_empty() {
            return Ok(());
        }
        Err(crate::selection::usage(
            "--case-glob selects development frame cases only (measure frames, plan frames, ab)",
        ))
    }

    pub(crate) fn request(&self, scenarios: &[String]) -> SelectionRequest {
        SelectionRequest {
            promises: self.promises.clone(),
            gates: self.gates.clone(),
            exclude_gates: self.exclude_gates.clone(),
            tags: self.tags.clone(),
            tools: self.tools.clone(),
            benches: self.benches.clone(),
            cases: self.cases.clone(),
            scenarios: scenarios.to_vec(),
            full: self.full,
        }
    }
}

#[derive(Debug, Parser)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct PlanArgs {
    #[command(subcommand)]
    ab: Option<PlanCommand>,
    #[arg(default_value = "all", value_parser = super::measure_selection_values())]
    tool: String,
    #[arg(long)]
    config: Option<PathBuf>,
    #[command(flatten)]
    selection: SelectionArgs,
    /// As `measure --scenario` (resources, capacity or residency only).
    #[arg(long = "scenario")]
    scenarios: Vec<String>,
    #[arg(long, help = "As measure --skip-bench")]
    skip_bench: bool,
    /// Emit the plan as JSON (schema `selection_plan`).
    #[arg(long)]
    json: bool,
    /// The run store whose history gives the expected time [default: as measure].
    #[arg(long)]
    database: Option<PathBuf>,
    /// What a fast screen (`measure --fast`) would run: its references and
    /// bands per case, its expected minutes and how often it is wrong.
    #[arg(long)]
    fast: bool,
    /// With --fast: a band floor, `criterion=1.15` or `probe=1.20` (repeatable).
    #[arg(long = "band-floor", value_name = "KIND=FACTOR", requires = "fast")]
    band_floors: Vec<String>,
}

/// `splens plan ab …`.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum PlanCommand {
    /// What `splens ab` would run: both sides, the blocks and the expected
    /// minutes (sides given as sources are built; nothing is timed).
    Ab(Box<crate::ab::AbArgs>),
}

/// `splens plan`: resolves the selection and prints the plan. Nothing is
/// built, launched, measured or written.
pub(crate) fn run(args: PlanArgs) -> Result<()> {
    if let Some(PlanCommand::Ab(ab)) = &args.ab {
        return crate::ab::plan(ab);
    }
    if args.tool == "frames" {
        return crate::frames::measure::plan(&crate::frames::measure::FramesArgs {
            config: args.config.clone(),
            database: args.database.clone(),
            request: args.selection.frames_request()?,
            require_full: false,
            json: args.json,
            parent_run_id: None,
            fast: None,
        });
    }
    if args.fast {
        args.selection.refuse_globs()?;
        return super::fast::preview::run(&super::fast::preview::Asked {
            tool: &args.tool,
            config: args.config.as_deref(),
            database: args.database.as_deref(),
            request: args.selection.request(&[]),
            band_floors: &args.band_floors,
        });
    }
    args.selection.refuse_globs()?;
    let config = LensConfig::load(args.config.as_deref())?;
    let options = MeasureOptions {
        skip_bench: args.skip_bench,
        fail_on_slow: false,
        index_only: false,
        scenarios: args.scenarios.clone(),
    };
    let request = args.selection.request(&args.scenarios);
    let (project, producers, mut selected) = resolve(&args.tool, &config, &options, &request)?;
    let path = crate::store::resolve(
        args.database.as_deref(),
        crate::config::database(args.config.as_deref())?.as_deref(),
    )?;
    let store = crate::store::Store::open_existing(&path).ok();
    crate::selection::with_history(
        &mut selected,
        &project,
        &producers,
        store.as_ref(),
        &config.project_root,
    );
    if args.json {
        println!("{}", serde_json::to_string_pretty(&selected.plan)?);
    } else {
        print!("{}", crate::selection::text(&selected.plan));
    }
    Ok(())
}

/// Resolves `request` for a run of `tool`: every usage or configuration
/// error is found here, before anything is built.
pub(crate) fn resolve(
    tool: &str,
    config: &LensConfig,
    options: &MeasureOptions,
    request: &SelectionRequest,
) -> Result<(Project, Vec<ToolProducer>, Selected)> {
    let specs = selected_producers(tool);
    validate_measure_options(&specs, options)
        .map_err(|e| crate::selection::usage(e.to_string()))?;
    let project = Project::read(&config.project_root)?;
    let producers = tool_producers(tool, &specs, options);
    let selected =
        crate::selection::select(tool, &project, &producers, request, options.skip_bench)?;
    Ok((project, producers, selected))
}

/// The store's view of each producer of the run.
pub(crate) fn tool_producers(
    tool: &str,
    specs: &[&ProducerSpec],
    options: &MeasureOptions,
) -> Vec<ToolProducer> {
    specs
        .iter()
        .map(|spec| {
            let mut producer = spec.for_store();
            if tool == "promises" {
                producer.only = promise_scenarios(producer.tool);
            }
            ToolProducer {
                reports: REPORTS.contains(&producer.tool),
                used: Used {
                    producer,
                    skip_bench: options.skip_bench,
                },
            }
        })
        .collect()
}

/// Ends the process with status 2 for a usage or configuration error.
pub(crate) fn exit_on_usage(result: Result<()>) -> Result<()> {
    if let Err(error) = &result {
        if let Some(usage) = error.downcast_ref::<crate::selection::Usage>() {
            eprintln!("error: {usage}");
            std::process::exit(2);
        }
    }
    result
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod replay;
