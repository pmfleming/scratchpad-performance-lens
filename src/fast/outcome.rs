//! What a screen measured and decided, whatever it screened (promise
//! cases, development frame cases or A/B pairs): its passes, every
//! observation taken, the screen of coordinates, and from them the rows the
//! store keeps and the `fast_screen` artifact.
use super::band::Floors;
use super::observe::Observation;
use super::report;
use super::screen::Screen;
use super::store::ObservationRow;
use crate::artifacts::fast_screen::{
    ErrorRates, FastPass, FastRow, FastScreen, FullCheck, Quarantine, SCHEMA_VERSION,
};
use std::collections::{BTreeMap, BTreeSet};

/// One observation as taken: its pass and attempt, and whether it counts.
#[derive(Clone, Debug)]
pub(crate) struct Taken {
    pub(crate) pass: u32,
    pub(crate) attempt: u32,
    pub(crate) scored: bool,
    pub(crate) unit: String,
    pub(crate) observation: Observation,
}

/// What a screen measured and decided.
#[derive(Default)]
pub(crate) struct Outcome {
    pub(crate) screen: Screen,
    pub(crate) passes: Vec<FastPass>,
    pub(crate) quarantined: Vec<Quarantine>,
    pub(crate) observations: Vec<Taken>,
    /// Why the screen is not usable, as found.
    pub(crate) problems: Vec<String>,
    /// References pinned by this run, and notes on unreferenced cases.
    pub(crate) pinned: usize,
    pub(crate) notes: Vec<String>,
    pub(crate) attempted: BTreeSet<String>,
}

impl Outcome {
    pub(crate) fn failed(error: &anyhow::Error) -> Self {
        Self {
            problems: vec![format!("the screen stopped: {error:#}")],
            ..Self::default()
        }
    }

    /// Records a pass's observations; those of cases outside `scored` were
    /// taken only because they run with a scored one.
    pub(crate) fn take(
        &mut self,
        (pass, attempt): (u32, u32),
        scored: &BTreeSet<String>,
        observations: &[(String, Observation)],
    ) {
        self.observations
            .extend(observations.iter().map(|(unit, observation)| Taken {
                pass,
                attempt,
                scored: scored.contains(&observation.case_id),
                unit: unit.clone(),
                observation: observation.clone(),
            }));
    }

    /// Marks a unit's first pass unscored (its replacement is scored).
    pub(crate) fn unscore_first(&mut self, cases: &BTreeSet<String>) {
        for taken in self.observations.iter_mut() {
            let first = taken.pass == 1 && taken.attempt == 0;
            if first && cases.contains(&taken.observation.case_id) {
                taken.scored = false;
            }
        }
    }
}

/// What a screen is, for its artifact.
pub(crate) struct Meta<'a> {
    pub(crate) tool: &'a str,
    pub(crate) run_id: &'a str,
    pub(crate) selected: usize,
    pub(crate) screen_only: bool,
    pub(crate) floors: Floors,
    pub(crate) rates: Option<ErrorRates>,
    pub(crate) factor_failures: Option<crate::artifacts::factor_failures::FactorFailures>,
}

/// The screen's artifact: its rows (joined with the full check), status,
/// first and last lines.
pub(crate) fn artifact(
    meta: Meta<'_>,
    outcome: &Outcome,
    rows: Vec<FastRow>,
    full_check: Option<FullCheck>,
) -> FastScreen {
    let status = report::status(&rows, &outcome.problems);
    let mut counts = BTreeMap::new();
    for row in &rows {
        *counts.entry(row.word.clone()).or_insert(0) += 1;
    }
    let mut screen = FastScreen {
        headline: report::headline(meta.tool, meta.selected, meta.screen_only),
        schema_version: SCHEMA_VERSION,
        run_id: meta.run_id.to_owned(),
        tool: meta.tool.to_owned(),
        promise_evidence: false,
        selected: meta.selected,
        attempted: outcome.attempted.len(),
        floors: meta.floors.record(),
        passes: outcome.passes.clone(),
        quarantined: outcome.quarantined.clone(),
        rows,
        full_check,
        error_rates: meta.rates,
        factor_failures: meta.factor_failures,
        counts,
        status,
        last_line: String::new(),
    };
    screen.last_line = report::last_line(&screen);
    screen
}

/// The observation rows the store keeps, each with what it showed.
pub(crate) fn observation_rows(outcome: &Outcome, run_id: &str) -> Vec<ObservationRow> {
    outcome
        .observations
        .iter()
        .enumerate()
        .map(|(ordinal, taken)| {
            let observation = &taken.observation;
            ObservationRow {
                run_id: run_id.to_owned(),
                ordinal: ordinal as i64,
                pass: i64::from(taken.pass),
                attempt: i64::from(taken.attempt),
                coordinate: observation.coordinate(),
                case_id: observation.case_id.clone(),
                protocol: observation.protocol.clone(),
                value: observation.value,
                category: observation.category.clone(),
                failure: observation
                    .failure
                    .as_ref()
                    .and_then(|f| serde_json::to_value(f).ok()),
                mark: mark(outcome, taken),
                scored: taken.scored,
                detail: Some(
                    serde_json::json!({"unit": taken.unit, "workload": observation.workload,
                    "metric": observation.metric, "limit": observation.limit}),
                ),
            }
        })
        .collect()
}

fn mark(outcome: &Outcome, taken: &Taken) -> String {
    if !taken.scored {
        return "not scored".into();
    }
    let Some(entry) = outcome.screen.entries.get(&taken.observation.coordinate()) else {
        return "not judged".into();
    };
    let index = taken.pass.saturating_sub(1) as usize;
    match entry.first.trigger() {
        Some(_) => entry
            .marks
            .get(index)
            .map_or_else(|| "taken".into(), super::vote::Mark::name),
        None => entry.word().name().into(),
    }
}

/// Writes `fast-screen.json` and `fast-screen.md` into `directory`; returns
/// their bytes for the store.
pub(crate) fn write(
    directory: &std::path::Path,
    screen: &FastScreen,
) -> anyhow::Result<(Vec<u8>, String)> {
    let json = serde_json::to_vec_pretty(screen)?;
    let markdown = report::markdown(screen);
    std::fs::create_dir_all(directory)?;
    std::fs::write(directory.join("fast-screen.json"), &json)?;
    std::fs::write(directory.join("fast-screen.md"), &markdown)?;
    Ok((json, markdown))
}

/// Ends a development screen (`measure frames --fast`, `ab --fast`): its
/// artifact written and stored with its rows, the run finished in the
/// store, its summary and last line printed; its exit status.
pub(crate) fn end_development(
    store: &crate::store::Store,
    directory: &std::path::Path,
    screen: Screened<'_>,
) -> anyhow::Result<()> {
    let run_id = screen.meta.run_id;
    let artifact = artifact(screen.meta, screen.outcome, screen.rows, screen.full_check);
    let (json, markdown) = write(directory, &artifact)?;
    let observations = observation_rows(screen.outcome, run_id);
    store.transaction(|store| {
        crate::store::record::file(store, run_id, "fast-screen.json", "artifact", &json)?;
        let bytes = markdown.as_bytes();
        crate::store::record::file(store, run_id, "fast-screen.md", "artifact", bytes)?;
        super::store::finish(store, &observations, &artifact.rows, run_id)
    })?;
    let status = if artifact.status.exit_code == 0 {
        "completed"
    } else {
        "failed"
    };
    let error = artifact.status.reasons.first().cloned();
    crate::frames::store::finish(store, run_id, status, error);
    print!("{}", report::text(&artifact));
    println!("Run directory: {}", directory.display());
    println!("{}", artifact.last_line);
    super::exit(artifact.status.exit_code)
}

/// A screen as it ends.
pub(crate) struct Screened<'a> {
    pub(crate) meta: Meta<'a>,
    pub(crate) outcome: &'a Outcome,
    pub(crate) rows: Vec<FastRow>,
    pub(crate) full_check: Option<FullCheck>,
}
