use crate::app_package;
use crate::artifacts;
use crate::artifacts::measure_run::LockMode;
use crate::config::LensConfig;
use crate::producers;
use anyhow::{bail, Result};
use clap::{builder::PossibleValuesParser, Parser, Subcommand};
use serde_json::json;
use std::collections::HashSet;
use std::path::PathBuf;

mod controls;
mod partial;
mod plan;
mod run_report;
mod run_store;
mod scope;

type ProducerRun = fn(&LensConfig, MeasureOptions) -> Result<()>;

const PRODUCERS: &[ProducerSpec] = &[
    ProducerSpec {
        standard_run: false,
        ..ProducerSpec::new(
            "residency",
            "residency_ladder.json",
            producers::residency::measure,
            &[],
        )
        .launching_own()
    },
    ProducerSpec::new(
        "slowspots",
        "slowspots.json",
        producers::slowspots,
        &["search_speed", "frame_budget", "promise_latency"],
    ),
    ProducerSpec::new(
        "frame-metrics",
        "frame_metrics.json",
        producers::frame_metrics,
        &[],
    )
    .with_probes(&["frame_metrics", "realistic_frame_metrics"]),
    ProducerSpec::new(
        "search",
        "search_speed.json",
        producers::search_speed,
        &["search_speed"],
    ),
    ProducerSpec::new(
        "search-workflows",
        "search_workflow_metrics.json",
        producers::search_workflows,
        &[],
    )
    .with_probes(&["search_workflow_metrics"]),
    ProducerSpec::new(
        "capacity",
        "capacity_report.json",
        producers::capacity_report,
        &[],
    )
    .with_probes(&["capacity_probe"]),
    ProducerSpec::new(
        "resources",
        "resource_profiles.json",
        producers::resource_profiles,
        &[],
    )
    .with_probes(&["resource_probe"]),
    ProducerSpec {
        standard_run: false,
        supports_index_only: true,
        ..ProducerSpec::new(
            "flamegraphs",
            "flamegraphs.json",
            producers::flamegraphs,
            &[],
        )
        .launching_own()
    },
    ProducerSpec::new(
        "speed-report",
        "speed_efficiency_report.json",
        producers::speed_efficiency_report,
        &[],
    ),
    ProducerSpec::new(
        "performance-review",
        "performance_review.json",
        producers::performance_review,
        &[],
    ),
    ProducerSpec::new(
        "project-code",
        "project_code_metrics.json",
        producers::project_code_metrics,
        &[],
    ),
];

static PROMISE_CAPACITY: ProducerSpec = ProducerSpec::new(
    "capacity",
    "capacity_report.json",
    producers::promise_capacity_report,
    &[],
)
.with_probes(&["capacity_probe"]);
static PROMISE_RESOURCES: ProducerSpec = ProducerSpec::new(
    "resources",
    "resource_profiles.json",
    producers::promise_resource_profiles,
    &[],
)
.with_probes(&["resource_probe"]);

/// Every producer as the run store knows it: what it writes and measures.
pub(crate) fn store_producers() -> Vec<crate::store::selection::Producer> {
    PRODUCERS.iter().map(ProducerSpec::for_store).collect()
}

#[derive(Clone, Copy, Debug)]
struct ProducerSpec {
    tool: &'static str,
    artifact: &'static str,
    run: ProducerRun,
    benchmarks: &'static [&'static str],
    /// Probe binaries the producer launches, built once per run.
    probes: &'static [&'static str],
    /// Launches executables it builds itself (residency probes, cargo flamegraph).
    launches_own: bool,
    standard_run: bool,
    supports_index_only: bool,
}

impl ProducerSpec {
    const fn new(
        tool: &'static str,
        artifact: &'static str,
        run: ProducerRun,
        benchmarks: &'static [&'static str],
    ) -> Self {
        Self {
            tool,
            artifact,
            run,
            benchmarks,
            probes: &[],
            launches_own: false,
            standard_run: true,
            supports_index_only: false,
        }
    }

    fn for_store(&self) -> crate::store::selection::Producer {
        crate::store::selection::Producer {
            tool: self.tool,
            artifact: self.artifact,
            benchmarks: self.benchmarks,
            probes: self.probes,
            only: None,
        }
    }

    const fn with_probes(self, probes: &'static [&'static str]) -> Self {
        Self { probes, ..self }
    }

    const fn launching_own(self) -> Self {
        Self {
            launches_own: true,
            ..self
        }
    }

    /// Whether the producer runs a bench executable or probe, which must run
    /// alone on the machine.
    fn launches(&self, options: &MeasureOptions) -> bool {
        self.launches_own
            || !self.probes.is_empty()
            || (!self.benchmarks.is_empty() && !options.skip_bench)
    }
}

#[derive(Debug, Parser)]
#[command(version, about = "Scratchpad performance measurement JSON producers")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    Measure(MeasureArgs),
    /// Show what a measure run would select, build and launch, and how long it
    /// should take; nothing is built or measured.
    Plan(plan::PlanArgs),
    /// The run store: where every measure run and imported result directory is kept.
    Db(crate::store::cli::DbArgs),
    /// Run a command under the machine lock: exclusive (timing) unless --shared
    /// (builds and tests). The command sees SPLENS_MACHINE_LOCK and does not
    /// take the lock again.
    Lock(LockArgs),
    Catalog(ConfigArgs),
    /// Generate promise definitions without inventing current verdicts.
    DescribePromises(DescribeArgs),
    /// Validate and report source-bound diagnostic trials.
    ImportResidency(ImportResidencyArgs),
    /// Optional setup-inclusive Callgrind companion; never latency evidence.
    MeasureInstructions(producers::instructions::Args),
    /// Check required measurements and project-owned budgets without running probes.
    Validate(ConfigArgs),
    Telemetry(ConfigArgs),
    Schema(SchemaArgs),
    /// Compare archived session latency without relaxing benchmark budgets.
    AcceptBaseline(crate::baselines::BaselineArgs),
    CompareBaseline(crate::baselines::BaselineArgs),
    CompareSessionBaseline(crate::session_tools::CompareSessionBaselineArgs),
    /// Archive independent large-dirty-save probe launches (opt-in diagnostic).
    MeasureLargeDirtySave(crate::session_tools::MeasureLargeDirtySaveArgs),
    /// Archive usage/archive/history maintenance and subsequent save samples.
    MeasureSessionMaintenance(crate::session_tools::MeasureLargeDirtySaveArgs),
}

#[derive(Debug, Parser)]
struct LockArgs {
    #[arg(long, help = "Take the lock shared, as builds and tests do")]
    shared: bool,
    #[arg(
        long,
        help = "Give up after this many seconds [default: SPLENS_LOCK_WAIT_SECS or 7200]"
    )]
    wait_secs: Option<u64>,
    /// The command and its arguments, after `--`.
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

#[derive(Debug, Parser)]
struct ImportResidencyArgs {
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long)]
    input: PathBuf,
    #[arg(long = "scenario")]
    scenarios: Vec<String>,
}

#[derive(Debug, Parser)]
struct DescribeArgs {
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long, default_value = "docs/promise-outcomes.md")]
    output: PathBuf,
}

#[derive(Debug, Parser)]
struct ConfigArgs {
    #[arg(long)]
    config: Option<PathBuf>,
}

#[derive(Debug, Parser)]
struct MeasureArgs {
    #[arg(default_value = "all", value_parser = measure_selection_values())]
    tool: String,
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long, help = "Skip Criterion runs (slowspots and search only)")]
    skip_bench: bool,
    #[arg(
        long,
        help = "Fail on threshold violations (slowspots and search only)"
    )]
    fail_on_slow: bool,
    #[arg(long, help = "Only index existing SVGs (flamegraphs only)")]
    index_only: bool,
    #[arg(
        long = "scenario",
        help = "Run only this scenario; repeat for several (resources, capacity or residency only)"
    )]
    scenarios: Vec<String>,
    #[command(flatten)]
    selection: plan::SelectionArgs,
    /// Refuse a partial selection (exit 4) before measuring anything: for
    /// final checks.
    #[arg(long)]
    require_full: bool,
    /// The run store [default: `database` in the config file, else
    /// $XDG_STATE_HOME/splens/perf.db].
    #[arg(long)]
    database: Option<PathBuf>,
}

fn measure_selection_values() -> PossibleValuesParser {
    PossibleValuesParser::new(
        ["all", "promises", "all-with-flamegraphs"]
            .into_iter()
            .chain(PRODUCERS.iter().map(|producer| producer.tool)),
    )
}

#[derive(Debug, Parser)]
struct SchemaArgs {
    #[command(subcommand)]
    command: SchemaCommand,
}

#[derive(Debug, Subcommand)]
enum SchemaCommand {
    Export(SchemaExportArgs),
}

#[derive(Debug, Parser)]
struct SchemaExportArgs {
    #[arg(long, default_value = "schemas")]
    output: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) struct MeasureOptions {
    pub skip_bench: bool,
    pub fail_on_slow: bool,
    pub index_only: bool,
    pub scenarios: Vec<String>,
}

pub fn run_cli() -> Result<()> {
    match Cli::parse().command {
        Command::Lock(args) => {
            let code = crate::machine_lock::run_locked(args.shared, args.wait_secs, &args.command)?;
            std::process::exit(code)
        }
        Command::Measure(args) => scope::exit_on_status(measure(args)),
        Command::Plan(args) => plan::exit_on_usage(plan::run(args)),
        Command::Db(args) => crate::store::cli::run(args),
        Command::Catalog(args) => catalog(args),
        Command::Telemetry(args) => telemetry(args),
        Command::Schema(args) => schema(args),
        Command::Validate(args) => validate(args),
        Command::ImportResidency(args) => {
            let c = LensConfig::load(args.config.as_deref())?;
            producers::residency::import(&c, &args.input, &args.scenarios)
        }
        Command::DescribePromises(args) => {
            let c = LensConfig::load(args.config.as_deref())?;
            producers::describe_promises(&c.project_root, &args.output)
        }
        other => run_diagnostic(other),
    }
}

/// The opt-in diagnostics and baseline tools.
fn run_diagnostic(command: Command) -> Result<()> {
    match command {
        Command::MeasureInstructions(args) => producers::instructions::measure(args),
        Command::AcceptBaseline(args) => crate::baselines::accept(args),
        Command::CompareBaseline(args) => crate::baselines::compare(args),
        Command::CompareSessionBaseline(args) => {
            crate::session_tools::compare_session_baseline(args)
        }
        Command::MeasureLargeDirtySave(args) => {
            crate::session_tools::measure_large_dirty_save(args)
        }
        Command::MeasureSessionMaintenance(args) => {
            crate::session_tools::measure_session_maintenance(args)
        }
        _ => unreachable!("run_cli handles every other command"),
    }
}

/// The plan digest a full `measure TOOL` of the project would have now: what
/// a review must carry to stand for a full run of it.
pub(crate) fn full_plan_digest(config: &LensConfig, tool: &str) -> Result<String> {
    let options = MeasureOptions {
        skip_bench: false,
        fail_on_slow: false,
        index_only: false,
        scenarios: Vec::new(),
    };
    let request = crate::artifacts::selection_plan::SelectionRequest::default();
    let (_, _, selected) = plan::resolve(tool, config, &options, &request)?;
    Ok(selected.plan.digest)
}

fn validate(args: ConfigArgs) -> Result<()> {
    let config = LensConfig::load(args.config.as_deref())?;
    producers::validate_registry(&config.project_root)?;
    let manifest = crate::outcomes::load(&config.project_root)?;
    if manifest.get("durability_policy").is_some() {
        crate::residency::validate_policy(&manifest["durability_policy"])?;
    }
    if manifest["diagnostics"].get("residency").is_some() {
        crate::residency::analyze(&manifest, Vec::new(), &[])?;
    }
    println!("Promise registry is satisfiable.");
    Ok(())
}

fn catalog(args: ConfigArgs) -> Result<()> {
    let config = LensConfig::load(args.config.as_deref())?;
    let tasks: Vec<_> = PRODUCERS
        .iter()
        .map(|producer| {
            json!({
                "id": format!("performance.{}", producer.tool),
                "category": "performance",
                "title": title_case(producer.tool),
                "output_artifacts": [config.output_dir.join(producer.artifact).to_string_lossy()],
            })
        })
        .chain(std::iter::once(json!({
            "id": "telemetry.app-package",
            "category": "telemetry",
            "title": "App Package",
            "output_artifacts": [],
        })))
        .collect();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "project_name": config.project_name,
            "tasks": tasks,
        }))?
    );
    Ok(())
}

fn telemetry(args: ConfigArgs) -> Result<()> {
    let _config = LensConfig::load(args.config.as_deref())?;
    println!(
        "{}",
        serde_json::to_string_pretty(&app_package::payload()?)?
    );
    Ok(())
}

fn schema(args: SchemaArgs) -> Result<()> {
    match args.command {
        SchemaCommand::Export(args) => artifacts::export_schemas(&args.output),
    }
}

fn measure(args: MeasureArgs) -> Result<()> {
    let config = LensConfig::load(args.config.as_deref())?;
    let options = MeasureOptions {
        skip_bench: args.skip_bench,
        fail_on_slow: args.fail_on_slow,
        index_only: args.index_only,
        scenarios: args.scenarios.clone(),
    };
    let request = args.selection.request(&args.scenarios);
    let place = scope::prepare(&args.tool, &config, &options, request, args.require_full)?;
    let mut partial = None;
    let result = measure_place(&args, &place, &options, &mut partial);
    place.finish(result, partial.as_ref())
}

/// Runs the prepared run: its producers, the store, its own directory, and
/// for a partial run its outcomes (left in `partial`).
fn measure_place(
    args: &MeasureArgs,
    place: &scope::Place,
    options: &MeasureOptions,
    partial: &mut Option<crate::artifacts::partial_outcomes::PartialOutcomes>,
) -> Result<()> {
    let config = &place.config;
    std::fs::create_dir_all(&config.output_dir)?;
    let selected = place.producers.clone();
    let mut run_report = run_report::RunReport::start(&config.output_dir, &args.tool, &selected)?;
    run_report.run_scope(place.scope())?;
    let mut writer = run_store::open(
        run_store::Opening {
            database: args.database.as_deref(),
            config_file: args.config.as_deref(),
            config,
            selection: &args.tool,
            selected: &selected,
            options,
            planned: place.planned(),
        },
        &mut run_report,
    )?;
    let outcome = crate::selection::active::with_scope(place.review_scope(), || {
        crate::selection::active::with(place.active(), || {
            crate::launch_log::with_log(|| {
                measure_run(
                    &args.tool,
                    config,
                    &selected,
                    options,
                    &mut run_report,
                    &mut writer,
                )
            })
        })
    });
    if let Err(error) = &outcome {
        run_report.record_error(error);
    }
    *partial = partial_outcomes(place, &outcome, &run_report, &mut writer)?;
    let success = matches!(&outcome, Ok(failures) if failures.is_empty());
    run_store::complete(&mut run_report, &mut writer, success)?;
    place.keep_full_run()?;
    let failures = outcome?;
    let store = run_store::check(&writer);
    if !failures.is_empty() {
        let store = store.err().map(|error| format!("\n- {error}"));
        bail!(
            "{} measure producer(s) failed:\n- {}{}",
            failures.len(),
            failures.join("\n- "),
            store.unwrap_or_default()
        );
    }
    store
}

/// A partial run's outcomes, written to its directory and the store.
fn partial_outcomes(
    place: &scope::Place,
    outcome: &Result<Vec<String>>,
    run_report: &run_report::RunReport,
    writer: &mut crate::store::writer::RunWriter,
) -> Result<Option<crate::artifacts::partial_outcomes::PartialOutcomes>> {
    let failures = match outcome {
        Ok(failures) => failures.clone(),
        Err(error) => vec![format!("{error:#}")],
    };
    let source_changed = run_report
        .payload()
        .source_check
        .as_ref()
        .is_some_and(|check| check.status == crate::artifacts::measure_run::SourceStatus::Changed);
    let ended = partial::Ended {
        failures: &failures,
        source_changed,
        store: writer.path(),
    };
    let Some(outcomes) = partial::outcomes(place, &ended) else {
        return Ok(None);
    };
    for (name, bytes) in partial::write(&place.directory, &outcomes)? {
        writer.attach(&name, &bytes);
    }
    Ok(Some(outcomes))
}

/// Takes the machine lock, builds once, runs the producers and checks the
/// sources, returning the producers' failures. An error stops the run.
fn measure_run(
    tool: &str,
    config: &LensConfig,
    selected: &[&ProducerSpec],
    options: &MeasureOptions,
    run_report: &mut run_report::RunReport,
    writer: &mut crate::store::writer::RunWriter,
) -> Result<Vec<String>> {
    let mut lock = crate::machine_lock::MeasureLock::new()?;
    run_report.machine_lock(lock.record())?;
    if matches!(
        tool,
        "all" | "promises" | "all-with-flamegraphs" | "performance-review"
    ) {
        producers::validate_registry(&config.project_root)?;
    }
    let root = &config.project_root;
    crate::builds::with_run_builds(root, || {
        crate::provenance::with_run_context(root, || {
            lock.hold(LockMode::Shared, "building")?;
            prebuild(config, selected, options);
            // Bind every producer's evidence to the sources as the builds left them.
            crate::provenance::context(root);
            lock.release();
            let mut failures =
                run_producers(config, selected, options, &mut lock, run_report, writer)?;
            failures.extend(check_sources(config, selected, run_report)?);
            Ok(failures)
        })
    })
}

/// Builds every probe and bench target the selected producers launch, one
/// Cargo call per kind, before any of them runs.
fn prebuild(config: &LensConfig, selected: &[&ProducerSpec], options: &MeasureOptions) {
    if !config.project_root.is_dir() {
        return;
    }
    let unique = |lists: &mut dyn Iterator<Item = &'static [&'static str]>| {
        let mut names: Vec<&str> = lists.flatten().copied().collect();
        names.sort_unstable();
        names.dedup();
        names
    };
    let probes = unique(&mut selected.iter().map(|producer| producer.probes));
    let mut benches = if options.skip_bench {
        Vec::new()
    } else {
        unique(&mut selected.iter().map(|producer| producer.benchmarks))
    };
    // A partial run builds only the suites it runs.
    if let Some(active) = crate::selection::active::current() {
        benches = active.suites(&benches);
    }
    crate::builds::prebuild(&config.project_root, &probes, &benches);
}

/// Computes the run's context again; if the sources changed under the run,
/// withdraws every artifact it wrote as evidence and returns why.
fn check_sources(
    config: &LensConfig,
    selected: &[&ProducerSpec],
    run_report: &mut run_report::RunReport,
) -> Result<Option<String>> {
    let Some(check) = crate::provenance::recheck_run_context(&config.project_root) else {
        return Ok(None);
    };
    let changed = check.changed.clone();
    run_report.source_check(check)?;
    if changed.is_empty() {
        return Ok(None);
    }
    let context = crate::provenance::context(&config.project_root);
    for producer in selected {
        let path = config.output_dir.join(producer.artifact);
        crate::provenance::withdraw(&path, &context, &changed)?;
    }
    // Artifacts written into the project count as sources unless Git ignores them.
    let hint = if config.output_dir.starts_with(&config.project_root) {
        format!(
            "; the output directory {} lies inside the project, so Git must ignore it",
            config.output_dir.display()
        )
    } else {
        String::new()
    };
    Ok(Some(format!(
        "the sources changed during the run ({}); nothing it wrote is evidence{hint}",
        changed.join(", ")
    )))
}

/// Runs the producers in order and returns their failures. Each producer
/// holds the machine lock exclusively when it launches anything and shared
/// otherwise, and lets it go when it ends.
fn run_producers(
    config: &LensConfig,
    selected: &[&ProducerSpec],
    options: &MeasureOptions,
    lock: &mut crate::machine_lock::MeasureLock,
    run_report: &mut run_report::RunReport,
    writer: &mut crate::store::writer::RunWriter,
) -> Result<Vec<String>> {
    let mut failures = Vec::new();
    let mut completed_benchmarks = HashSet::new();
    for (ordinal, producer) in selected.iter().enumerate() {
        let mut producer_options = options.clone();
        // A suite an earlier producer measured successfully is read, not rerun.
        producer_options.skip_bench |= !producer.benchmarks.is_empty()
            && producer
                .benchmarks
                .iter()
                .all(|benchmark| completed_benchmarks.contains(benchmark));
        let mode = if producer.launches(&producer_options) {
            LockMode::Exclusive
        } else {
            LockMode::Shared
        };
        lock.hold(mode, producer.tool)?;
        let result = run_reported(config, producer, producer_options, run_report)?;
        lock.release();
        // Rows go to the store between producers, never while anything is timed.
        writer.producer(ordinal, run_report.payload());
        match result {
            Ok(()) if !options.skip_bench => {
                completed_benchmarks.extend(producer.benchmarks.iter().copied())
            }
            Ok(()) => {}
            Err(error) => failures.push(format!("{}: {error:#}", producer.tool)),
        }
    }
    Ok(failures)
}

/// Runs one producer between its rows of the run report.
fn run_reported(
    config: &LensConfig,
    producer: &ProducerSpec,
    options: MeasureOptions,
    run_report: &mut run_report::RunReport,
) -> Result<Result<()>> {
    run_report.begin(producer, options.clone())?;
    eprintln!("Starting {}...", producer.tool);
    let start = std::time::Instant::now();
    let result = run_producer(config, producer, options);
    let elapsed = start.elapsed();
    run_report.finish(producer, elapsed, &result)?;
    let outcome = if result.is_ok() {
        "completed"
    } else {
        "failed"
    };
    eprintln!(
        "{} finished in {:.2}s ({outcome})",
        producer.tool,
        elapsed.as_secs_f64()
    );
    if let Err(error) = &result {
        eprintln!("{} failed: {error:#}", producer.tool);
    }
    Ok(result)
}

fn run_producer(
    config: &LensConfig,
    producer: &ProducerSpec,
    options: MeasureOptions,
) -> Result<()> {
    // Remove both files before invocation: an early failure must never refresh old evidence.
    let path = config.output_dir.join(producer.artifact);
    for old in [&path, &crate::provenance::sidecar(&path)] {
        match std::fs::remove_file(old) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    let started = crate::provenance::timestamp();
    crate::provenance::with_run_snapshot(&config.project_root, || {
        let result = (producer.run)(config, options);
        if path.exists() {
            // The snapshot is lazy: benchmark code first requests it after Cargo exits;
            // other probes first request it here. Reports reuse their read snapshot.
            let context = crate::provenance::context(&config.project_root);
            crate::provenance::record(
                config,
                producer.artifact,
                started,
                &context,
                result.is_ok(),
            )?;
        }
        result
    })
}

fn selected_producers(selection: &str) -> Vec<&'static ProducerSpec> {
    match selection {
        "promises" => PRODUCERS
            .iter()
            .filter(|producer| producer.standard_run && producer.tool != "project-code")
            .map(|producer| match producer.tool {
                "capacity" => &PROMISE_CAPACITY,
                "resources" => &PROMISE_RESOURCES,
                _ => producer,
            })
            .collect(),
        "all" => PRODUCERS
            .iter()
            .filter(|producer| producer.standard_run)
            .collect(),
        "all-with-flamegraphs" => PRODUCERS
            .iter()
            .filter(|p| p.standard_run || p.tool == "flamegraphs")
            .collect(),
        tool => PRODUCERS
            .iter()
            .find(|producer| producer.tool == tool)
            .into_iter()
            .collect(),
    }
}

fn validate_measure_options(selected: &[&ProducerSpec], options: &MeasureOptions) -> Result<()> {
    if !options.scenarios.is_empty()
        && (selected.len() != 1
            || !matches!(selected[0].tool, "resources" | "capacity" | "residency"))
    {
        bail!("--scenario only applies to a resources, capacity or residency run; it cannot narrow a promise review");
    }
    if options.fail_on_slow
        && !selected
            .iter()
            .any(|producer| !producer.benchmarks.is_empty())
    {
        bail!("--fail-on-slow only applies to slowspots and search");
    }
    if options.index_only && !selected.iter().any(|producer| producer.supports_index_only) {
        bail!("--index-only only applies to flamegraphs");
    }
    Ok(())
}

fn title_case(tool: &str) -> String {
    tool.split('-')
        .map(crate::shared::capitalize)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::{run_producer, LensConfig, MeasureOptions, ProducerSpec};
    use crate::provenance;
    use anyhow::{bail, Result};

    #[test]
    fn focused_probe_selection_cannot_narrow_promise_verification() {
        let options = MeasureOptions {
            skip_bench: false,
            fail_on_slow: false,
            index_only: false,
            scenarios: vec!["session_persist_cost".into()],
        };
        assert!(
            super::validate_measure_options(&super::selected_producers("resources"), &options)
                .is_ok()
        );
        assert!(
            super::validate_measure_options(&super::selected_producers("capacity"), &options)
                .is_ok()
        );
        for selection in ["promises", "all", "performance-review", "search"] {
            assert!(super::validate_measure_options(
                &super::selected_producers(selection),
                &options
            )
            .is_err());
        }
    }

    #[test]
    fn promise_run_keeps_measurements_and_reports_in_dependency_order() {
        let selected = super::selected_producers("promises");
        assert_eq!(
            selected.iter().map(|p| p.tool).collect::<Vec<_>>(),
            [
                "slowspots",
                "frame-metrics",
                "search",
                "search-workflows",
                "capacity",
                "resources",
                "speed-report",
                "performance-review"
            ]
        );
        assert!(std::ptr::eq(selected[4], &super::PROMISE_CAPACITY));
        assert!(std::ptr::eq(selected[5], &super::PROMISE_RESOURCES));
        assert_eq!(super::selected_producers("all").len(), 9);
    }

    #[test]
    fn early_failure_cannot_restamp_old_partial_and_new_output_binds_post_run_inputs() -> Result<()>
    {
        let root = crate::provenance::git_fixture()?;
        let config = LensConfig::fixture(root.path());
        let path = config.output_dir.join("test.json");
        let old_context = provenance::context(root.path());
        std::fs::write(&path, r#"{"meta":{"probe_status":"partial"}}"#)?;
        provenance::record(&config, "test.json", 0.0, &old_context, false)?;
        let options = MeasureOptions {
            skip_bench: true,
            fail_on_slow: false,
            index_only: false,
            scenarios: Vec::new(),
        };
        let early = ProducerSpec::new(
            "test",
            "test.json",
            |_, _| bail!("typed decode failed"),
            &[],
        );
        assert!(run_producer(&config, &early, options.clone()).is_err());
        assert!(!path.exists());
        assert!(!provenance::sidecar(&path).exists());
        let fresh = ProducerSpec::new(
            "test",
            "test.json",
            |config, _| {
                std::fs::write(config.project_root.join("Cargo.lock"), "after")?;
                std::fs::write(
                    config.output_dir.join("test.json"),
                    r#"{"meta":{"probe_status":"partial"}}"#,
                )?;
                bail!("fresh partial evidence")
            },
            &[],
        );
        assert!(run_producer(&config, &fresh, options).is_err());
        assert_eq!(provenance::validity(&path, &old_context), "stale");
        assert_eq!(
            provenance::validity(&path, &provenance::context(root.path())),
            "valid"
        );
        Ok(())
    }

    #[test]
    fn a_source_edit_during_the_run_withdraws_its_evidence() -> Result<()> {
        let root = crate::provenance::git_fixture()?;
        let config = LensConfig::fixture(root.path());
        let producer = ProducerSpec::new("test", "test.json", |_, _| Ok(()), &[]);
        let mut report =
            super::run_report::RunReport::start(&config.output_dir, "test", &[&producer])?;
        let path = config.output_dir.join("test.json");
        let (reason, context) = provenance::with_run_context(root.path(), || -> Result<_> {
            let context = provenance::context(root.path());
            std::fs::write(&path, "[]")?;
            provenance::record(&config, "test.json", 0.0, &context, true)?;
            assert!(super::check_sources(&config, &[&producer], &mut report)?.is_none());
            assert_eq!(provenance::validity(&path, &context), "valid");
            std::fs::write(root.path().join("Cargo.lock"), "edited during the run")?;
            Ok((
                super::check_sources(&config, &[&producer], &mut report)?,
                context,
            ))
        })?;
        assert!(reason.unwrap().contains("source_fingerprint"));
        assert_eq!(provenance::validity(&path, &context), "failed");
        report.complete(false)?;
        let run: serde_json::Value =
            serde_json::from_slice(&std::fs::read(config.output_dir.join("measure_run.json"))?)?;
        assert_eq!(run["source_check"]["status"], "changed");
        Ok(())
    }
}
