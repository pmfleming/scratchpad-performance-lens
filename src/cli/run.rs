//! One `measure` run from its request to its exit: resolve the selection,
//! run the producers with the store and the run's scope, keep what it
//! wrote, and for a partial run judge its outcomes.
use super::{
    measure_run, partial, plan, run_report, run_store, scope, MeasureArgs, MeasureOptions,
};
use crate::config::LensConfig;
use anyhow::{bail, Result};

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

pub(super) fn measure(args: MeasureArgs) -> Result<()> {
    crate::quiet::set_wait(args.fast.quiet_wait);
    if args.fast.fast && args.tool != "frames" {
        return super::fast::measure(&args);
    }
    if args.tool == "frames" {
        let frames = crate::frames::measure::FramesArgs {
            config: args.config.clone(),
            database: args.database.clone(),
            request: args.selection.frames_request()?,
            require_full: args.require_full,
            json: false,
            parent_run_id: None,
            fast: args.fast.fast.then(|| crate::fast::Flags {
                screen_only: args.fast.screen_only,
                band_floors: args.fast.band_floors.clone(),
                quiet_wait: args.fast.quiet_wait,
            }),
        };
        return crate::frames::measure::measure(&frames, std::env::args().skip(1).collect());
    }
    args.selection.refuse_globs()?;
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
pub(super) fn measure_place(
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
    let highlight = highlight(place, &mut writer);
    let success = matches!(&outcome, Ok(failures) if failures.is_empty());
    run_store::complete(&mut run_report, &mut writer, success)?;
    say_at_end(place, highlight.as_ref());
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

/// The run's last words: failures by the declared factor, and the hash
/// control around each timed producer whatever its size.
fn say_at_end(
    place: &scope::Place,
    highlight: Option<&crate::artifacts::factor_failures::FactorFailures>,
) {
    if let Some(highlight) = highlight {
        eprint!("{}", crate::highlight::text(highlight));
    }
    let artifacts: Vec<&str> = place
        .producers
        .iter()
        .filter(|p| !p.probes.is_empty() || !p.benchmarks.is_empty())
        .map(|p| p.artifact)
        .collect();
    let drift = crate::quiet::drift(&place.config.output_dir, &artifacts);
    eprint!("{}", crate::quiet::drift_text(&drift));
}

/// The gates this run measured at the declared factor times their budget
/// or more, kept in the store; none when it measured none of them.
fn highlight(
    place: &scope::Place,
    writer: &mut crate::store::writer::RunWriter,
) -> Option<crate::artifacts::factor_failures::FactorFailures> {
    let names: Vec<&str> = place
        .producers
        .iter()
        .map(|producer| producer.artifact)
        .filter(|name| crate::highlight::ARTIFACTS.contains(name))
        .collect();
    if names.is_empty() {
        return None;
    }
    let found = crate::highlight::of_artifacts(
        &place.config.output_dir,
        &place.config.project_root,
        &names,
    );
    writer.rows("failures by the declared factor", |store, run_id| {
        crate::highlight::store(store, run_id, &found)
    });
    Some(found)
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
