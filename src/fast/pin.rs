//! `splens pin --run RUN [--case …]`: make a run's clean first observations
//! the frozen references, superseding the current ones (which are kept,
//! with a pointer to their successor). A normal run's cases are pinned when
//! their producer ran on a quiet machine; a fast run's first-pass
//! observations stay provisional (only a normal run makes a reference
//! final). An A/B run has no references: its centre is 1.
use super::band::{Band, Floors};
use super::history::{self, History};
use super::observe::{Kind, Observation};
use super::reference::{self, Reference, Source};
use crate::store::{as_number, as_text, Store};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use turso::Value as Sql;

/// `splens pin`.
#[derive(Clone, Debug, clap::Args)]
pub(crate) struct PinArgs {
    /// The run whose clean first observations become the references.
    #[arg(long)]
    pub(crate) run: String,
    /// Only this case, by inventory id (repeatable).
    #[arg(long = "case", value_name = "ID")]
    pub(crate) cases: Vec<String>,
    /// Why, kept with the references.
    #[arg(long)]
    pub(crate) reason: Option<String>,
    /// A band floor, `criterion=1.15` or `probe=1.20` (repeatable).
    #[arg(long = "band-floor", value_name = "KIND=FACTOR")]
    pub(crate) band_floors: Vec<String>,
    #[arg(long)]
    pub(crate) config: Option<PathBuf>,
    /// The run store [default: as measure].
    #[arg(long)]
    pub(crate) database: Option<PathBuf>,
}

/// The pinned run as the store records it.
struct Pinned {
    project_id: String,
    env_id: String,
    started_at: f64,
    fast: bool,
}

/// `splens pin`.
pub(crate) fn run(args: &PinArgs) -> Result<()> {
    let config = crate::config::LensConfig::load(args.config.as_deref())?;
    let database = crate::store::resolve(
        args.database.as_deref(),
        crate::config::database(args.config.as_deref())?.as_deref(),
    )?;
    let store = Store::open(&database)?;
    let pinned = pinned_run(&store, &args.run)?;
    let manifest = crate::outcomes::load(&config.project_root).unwrap_or_default();
    let floors = Floors::read(&manifest, &args.band_floors)?;
    let cases = cases(&store, &args.run, &args.cases)?;
    let reason = args
        .reason
        .clone()
        .unwrap_or_else(|| format!("pinned by hand from run {}", args.run));
    let context = Pinning {
        store: &store,
        run: &pinned,
        run_id: &args.run,
        manifest: &manifest,
        floors,
        reason: &reason,
    };
    let (references, skipped) = if pinned.fast {
        (from_fast(&context, &cases)?, Vec::new())
    } else {
        from_normal(&context, &cases)?
    };
    let superseded = write(&store, &pinned, &references)?;
    for line in &skipped {
        println!("not pinned: {line}");
    }
    println!(
        "pinned {} reference(s) of {} case(s) from {}{} ({superseded} superseded, kept)",
        references.len(),
        cases.len() - skipped.len(),
        args.run,
        if pinned.fast {
            ", provisional (a fast run)"
        } else {
            ""
        }
    );
    Ok(())
}

/// Pins `references` in one transaction; how many superseded a current one.
fn write(store: &Store, pinned: &Pinned, references: &[Reference]) -> Result<usize> {
    store.transaction(|store| {
        let before = reference::current(store, &pinned.project_id, &pinned.env_id)?;
        reference::pin(store, references)?;
        Ok(references
            .iter()
            .filter(|r| {
                before.contains_key(&reference::key(&r.coordinate, &r.definition, &r.protocol))
            })
            .count())
    })
}

/// What pinning reads.
struct Pinning<'a> {
    store: &'a Store,
    run: &'a Pinned,
    run_id: &'a str,
    manifest: &'a Value,
    floors: Floors,
    reason: &'a str,
}

impl Pinning<'_> {
    fn source<'s>(&'s self, definition: &'s str) -> Source<'s> {
        Source {
            project_id: &self.run.project_id,
            definition,
            machine: &self.run.env_id,
            run_id: Some(self.run_id),
            origin: "pinned",
            provisional: self.run.fast,
            observed_at: self.run.started_at,
            reason: self.reason.to_owned(),
        }
    }
}

fn pinned_run(store: &Store, run_id: &str) -> Result<Pinned> {
    let rows = store.rows(
        "SELECT project_id, env_id, provenance, status, started_at FROM run WHERE run_id = ?1",
        vec![Sql::Text(run_id.into())],
    )?;
    let row = rows
        .first()
        .with_context(|| format!("no run {run_id} in the store"))?;
    let status = as_text(&row[3]).unwrap_or_default();
    if status == "running" {
        bail!("run {run_id} has not finished");
    }
    if as_text(&row[2]).as_deref() == Some("asserted_by_import") {
        bail!("run {run_id} was imported without provenance: it cannot be a reference");
    }
    let count = |table: &str, extra: &str| -> Result<i64> {
        if !store.has_table(table) {
            return Ok(0);
        }
        store.integer(
            &format!("SELECT COUNT(*) FROM {table} WHERE run_id = ?1 {extra}"),
            vec![Sql::Text(run_id.into())],
        )
    };
    if count("frame_run", "AND purpose = 'ab'")? > 0 && count("fast_run", "")? == 0 {
        bail!("run {run_id} is an A/B comparison: its centre is always 1, it has no references");
    }
    Ok(Pinned {
        project_id: as_text(&row[0]).unwrap_or_default(),
        env_id: as_text(&row[1])
            .with_context(|| format!("run {run_id} recorded no environment"))?,
        started_at: as_number(&row[4]).unwrap_or_default(),
        fast: count("fast_run", "")? > 0,
    })
}

/// The run's selected cases and their definitions (only `wanted`, when
/// given; each must be one of them).
fn cases(store: &Store, run_id: &str, wanted: &[String]) -> Result<BTreeMap<String, String>> {
    let rows = store.rows(
        "SELECT case_id, case_def_id FROM run_item WHERE run_id = ?1 AND disposition = 'selected'",
        vec![Sql::Text(run_id.into())],
    )?;
    let all: BTreeMap<String, String> = rows
        .iter()
        .filter_map(|row| Some((as_text(&row[0])?, as_text(&row[1])?)))
        .collect();
    if let Some(missing) = wanted.iter().find(|case| !all.contains_key(*case)) {
        return Err(crate::selection::usage(format!(
            "run {run_id} did not measure {missing}"
        )));
    }
    Ok(all
        .into_iter()
        .filter(|(case, _)| wanted.is_empty() || wanted.contains(case))
        .collect())
}

/// A normal run's clean cases: their producer quiet, their observations.
fn from_normal(
    context: &Pinning<'_>,
    cases: &BTreeMap<String, String>,
) -> Result<(Vec<Reference>, Vec<String>)> {
    let mut history = History::new(
        context.store,
        context.manifest,
        &context.run.project_id,
        &context.run.env_id,
    )?;
    let mut references = Vec::new();
    let mut skipped = Vec::new();
    for (case_id, definition) in cases {
        match observed(context, case_id)? {
            Ok(observations) => {
                for observation in &observations {
                    let logs = history.spread(case_id, definition, &observation.coordinate())?;
                    let band = Band::new(
                        observation.value.unwrap_or(1.0),
                        observation.kind.floor(&context.floors),
                        &logs,
                    );
                    let mut new = Reference::new(observation, &band, &context.source(definition));
                    new.spread_observations = logs.len() as i64;
                    references.push(new);
                }
            }
            Err(why) => skipped.push(format!("{case_id}: {why}")),
        }
    }
    Ok((references, skipped))
}

/// The case's observations in the pinned run, or why they are not clean.
fn observed(
    context: &Pinning<'_>,
    case_id: &str,
) -> Result<std::result::Result<Vec<Observation>, String>> {
    for name in history::artifacts_of(case_id) {
        let Some(json) = history::artifact(context.store, context.run_id, name)? else {
            continue;
        };
        let mine: Vec<Observation> =
            super::observe::artifact(name, &json, context.manifest, &|_| {
                super::observe::CRITERION_SUITE.into()
            })
            .into_iter()
            .filter(|o| o.case_id == case_id)
            .collect();
        if mine.is_empty() {
            continue;
        }
        let quiet = history::producer_quiet(context.store, context.run_id, name)?;
        if !quiet.quiet {
            return Ok(Err(format!(
                "{name} was not measured on a quiet machine ({})",
                quiet.why
            )));
        }
        return Ok(Ok(mine));
    }
    Ok(Err("the run's artifacts do not report it".into()))
}

/// A fast run's scored first-pass observations, provisional.
fn from_fast(context: &Pinning<'_>, cases: &BTreeMap<String, String>) -> Result<Vec<Reference>> {
    let rows = context.store.rows(
        "SELECT case_id, protocol, value, category, failure, detail FROM fast_observation \
         WHERE run_id = ?1 AND pass = 1 AND scored = 1 ORDER BY ordinal",
        vec![Sql::Text(context.run_id.into())],
    )?;
    let mut references = Vec::new();
    for row in &rows {
        let Some(observation) = fast_observation(row) else {
            continue;
        };
        let Some(definition) = cases.get(&observation.case_id) else {
            continue;
        };
        let band = Band::new(
            observation.value.unwrap_or(1.0),
            observation.kind.floor(&context.floors),
            &[],
        );
        references.push(Reference::new(
            &observation,
            &band,
            &context.source(definition),
        ));
    }
    Ok(references)
}

fn fast_observation(row: &[Sql]) -> Option<Observation> {
    let case_id = as_text(&row[0])?;
    let detail: Value = serde_json::from_str(&as_text(&row[5])?).ok()?;
    let kind = if case_id.starts_with("criterion/") || case_id.starts_with("development/") {
        Kind::Criterion
    } else {
        Kind::Probe
    };
    Some(Observation {
        workload: detail["workload"].as_f64(),
        metric: detail["metric"].as_str()?.to_owned(),
        value: as_number(&row[2]),
        limit: detail["limit"].as_f64(),
        category: as_text(&row[3]),
        failure: as_text(&row[4]).and_then(|text| serde_json::from_str(&text).ok()),
        protocol: as_text(&row[1])?,
        kind,
        case_id,
    })
}
