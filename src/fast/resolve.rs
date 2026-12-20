//! The references a screen compares with, resolved before anything is
//! timed: every current reference of the selected cases, and for a case
//! with none, references pinned now from its newest eligible run (with the
//! band's width frozen from that case's own spread when there is enough of
//! it). A case with no eligible run stays unreferenced.
use super::band::{Band, Floors};
use super::history::History;
use super::observe::Observation;
use super::reference::{self, Reference, Source};
use crate::store::Store;
use anyhow::Result;
use serde_json::Value;
use std::collections::BTreeMap;

/// Where references are kept: the project and the machine.
pub(crate) struct Scope<'a> {
    pub(crate) project_id: &'a str,
    /// The environment id: references never cross machines.
    pub(crate) machine: &'a str,
    pub(crate) manifest: &'a Value,
    pub(crate) floors: Floors,
}

/// The references of a screen and what resolving them found.
#[derive(Default)]
pub(crate) struct Resolved {
    pub(crate) references: BTreeMap<String, Reference>,
    /// Pinned now, from history: to be written.
    pub(crate) new: Vec<Reference>,
    /// Why cases have no reference.
    pub(crate) notes: Vec<String>,
}

/// The references for `cases` (case id and definition).
pub(crate) fn resolve(
    store: &Store,
    scope: &Scope<'_>,
    cases: &BTreeMap<String, String>,
) -> Result<Resolved> {
    let mut resolved = Resolved {
        references: reference::current(store, scope.project_id, scope.machine)?,
        ..Resolved::default()
    };
    let mut history = History::new(store, scope.manifest, scope.project_id, scope.machine)?;
    for (case_id, definition) in cases {
        let pinned = resolved
            .references
            .values()
            .any(|r| &r.case_id == case_id && &r.definition == definition);
        if !pinned {
            from_newest(&mut history, scope, (case_id, definition), &mut resolved)?;
        }
    }
    Ok(resolved)
}

/// Pins a case's references from its newest eligible run, or notes why it
/// has none.
fn from_newest(
    history: &mut History<'_>,
    scope: &Scope<'_>,
    (case_id, definition): (&str, &str),
    resolved: &mut Resolved,
) -> Result<()> {
    let mut skipped = Vec::new();
    let Some((run, observations)) = history.newest(case_id, definition, &mut skipped)? else {
        resolved.notes.push(unreferenced(case_id, &skipped));
        return Ok(());
    };
    for observation in &observations {
        let new = from_history(history, scope, definition, &run, observation)?;
        let key = reference::key(&new.coordinate, definition, &new.protocol);
        resolved.references.insert(key, new.clone());
        resolved.new.push(new);
    }
    Ok(())
}

fn unreferenced(case_id: &str, skipped: &[String]) -> String {
    if skipped.is_empty() {
        format!("{case_id}: no earlier run on this machine")
    } else {
        format!("{case_id}: no eligible run ({})", skipped.join("; "))
    }
}

fn from_history(
    history: &mut History<'_>,
    scope: &Scope<'_>,
    definition: &str,
    run: &super::history::Candidate,
    observation: &Observation,
) -> Result<Reference> {
    let logs = history.spread(&observation.case_id, definition, &observation.coordinate())?;
    let band = Band::new(
        observation.value.unwrap_or(1.0),
        observation.kind.floor(&scope.floors),
        &logs,
    );
    let source = Source {
        project_id: scope.project_id,
        definition,
        machine: scope.machine,
        run_id: Some(&run.run_id),
        origin: "history",
        provisional: run.verified_import,
        observed_at: run.started_at,
        reason: format!(
            "the newest eligible run measuring the case ({} eligible observation(s) of one build)",
            logs.len()
        ),
    };
    let mut new = Reference::new(observation, &band, &source);
    new.spread_observations = logs.len() as i64;
    Ok(new)
}

/// A provisional reference from a first clean fast observation of a
/// coordinate that had none.
pub(crate) fn provisional(
    scope: &Scope<'_>,
    definition: &str,
    run_id: &str,
    observation: &Observation,
) -> Reference {
    let band = Band::new(
        observation.value.unwrap_or(1.0),
        observation.kind.floor(&scope.floors),
        &[],
    );
    let source = Source {
        project_id: scope.project_id,
        definition,
        machine: scope.machine,
        run_id: Some(run_id),
        origin: "fast",
        provisional: true,
        observed_at: crate::provenance::timestamp(),
        reason: "the first clean fast observation; provisional until pinned from a normal run"
            .into(),
    };
    Reference::new(observation, &band, &source)
}

/// Provisional references for the coordinates of a screen that had none,
/// from its scored first-pass observations: clean (the case did not fail),
/// complete, and not from a quarantined unit whose replacement agreed.
pub(crate) fn provisional_from(
    outcome: &super::outcome::Outcome,
    scope: &Scope<'_>,
    definition: &dyn Fn(&str) -> Option<String>,
    run_id: &str,
) -> Vec<Reference> {
    let first: Vec<&Observation> = outcome
        .observations
        .iter()
        .filter(|taken| taken.pass == 1 && taken.scored)
        .filter(|taken| {
            !outcome
                .quarantined
                .iter()
                .any(|q| q.replacement_agreed && q.unit == taken.unit)
        })
        .map(|taken| &taken.observation)
        .collect();
    let failed: std::collections::BTreeSet<&str> = first
        .iter()
        .filter(|o| o.failure.is_some())
        .map(|o| o.case_id.as_str())
        .collect();
    first
        .into_iter()
        .filter(|o| !failed.contains(o.case_id.as_str()))
        .filter(|o| o.metric == super::observe::STATUS || o.value.is_some())
        .filter(|o| {
            outcome
                .screen
                .entries
                .get(&o.coordinate())
                .is_some_and(|entry| entry.reference.is_none())
        })
        .filter_map(|o| Some(provisional(scope, &definition(&o.case_id)?, run_id, o)))
        .collect()
}
