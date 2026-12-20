//! After the screen: the focused normal-protocol check of what it left
//! changed, unresolved or newly failing (their fixture groups, indivisible
//! producers and controls come along, as in any partial run; never the
//! whole suite, never a promise's closure unless `--escalate-promises`), as
//! a linked child run with its own id and directory; or with
//! `--screen-only`, its command. Then the joined report.
use super::{cases_request, options, Prepared};
use crate::artifacts::fast_screen::{FastScreen, FullCheck};
use crate::artifacts::selection_plan::SelectionRequest;
use crate::cli::{run, scope, MeasureArgs};
use crate::fast::observe::{self, Observation};
use crate::fast::outcome::{Meta, Outcome};
use crate::fast::report::{self, Child};
use anyhow::Result;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The screen's artifact, after the full check when one runs.
pub(super) fn finish(
    args: &MeasureArgs,
    prepared: &Prepared,
    outcome: &mut Outcome,
) -> Result<FastScreen> {
    let flagged = outcome.screen.flagged_cases();
    let request = request(prepared, &flagged, args.fast.escalate_promises);
    let command = command(args, prepared, &request);
    let mut full_check = (!flagged.is_empty()).then(|| FullCheck {
        command,
        cases: flagged.iter().cloned().collect(),
        screen_only: args.fast.screen_only,
        ..FullCheck::default()
    });
    let mut child = None;
    if let Some(check) = full_check.as_mut().filter(|check| !check.screen_only) {
        match run_child(args, prepared, &request) {
            Ok((ran, observations)) => {
                *check = ran.with(check);
                child = Some(observations);
            }
            Err(error) => outcome
                .problems
                .push(format!("the full check could not run: {error:#}")),
        }
    }
    let now = crate::provenance::timestamp();
    let joined = child.as_ref().map(|observations| Child {
        run_id: full_check
            .as_ref()
            .and_then(|check| check.run_id.as_deref())
            .unwrap_or_default(),
        observations,
    });
    let rows = report::rows(&outcome.screen, now, joined.as_ref());
    let failed: Vec<String> = outcome
        .notes
        .iter()
        .filter(|note| note.contains("(pass"))
        .map(|note| format!("a producer failed: {note}"))
        .collect();
    outcome.problems.extend(failed);
    let meta = Meta {
        tool: &prepared.tool,
        run_id: &prepared.run_id,
        selected: prepared.definitions.len(),
        screen_only: args.fast.screen_only,
        floors: prepared.floors,
        rates: rates(args, prepared),
        factor_failures: Some(crate::highlight::of_directory(
            &prepared.directory.join("pass-1"),
            &prepared.config.project_root,
        )),
    };
    Ok(crate::fast::outcome::artifact(
        meta, outcome, rows, full_check,
    ))
}

/// How often a screen with the criterion floor is wrong on this machine.
fn rates(
    args: &MeasureArgs,
    prepared: &Prepared,
) -> Option<crate::artifacts::fast_screen::ErrorRates> {
    let database = crate::store::resolve(
        args.database.as_deref(),
        crate::config::database(args.config.as_deref())
            .ok()?
            .as_deref(),
    )
    .ok()?;
    let store = crate::store::Store::open_existing(&database).ok();
    let machine = crate::frames::store::machine_identity(&prepared.config.project_root);
    Some(crate::fast::rates::for_machine(
        store.as_ref(),
        &machine,
        prepared.floors.criterion,
    ))
}

/// The full check's selection: the flagged cases, or with
/// `--escalate-promises` every promise resting on one of them.
fn request(prepared: &Prepared, flagged: &BTreeSet<String>, promises: bool) -> SelectionRequest {
    if !promises {
        return cases_request(flagged);
    }
    let owners: BTreeSet<String> = prepared
        .project
        .inventory
        .promises
        .iter()
        .filter(|link| flagged.contains(&link.case_id))
        .map(|link| link.promise.clone())
        .collect();
    SelectionRequest {
        promises: owners.into_iter().collect(),
        ..SelectionRequest::default()
    }
}

/// The exact command of the full check.
fn command(args: &MeasureArgs, prepared: &Prepared, request: &SelectionRequest) -> String {
    let mut words = vec!["splens".to_owned(), "measure".into(), prepared.tool.clone()];
    for case in &request.cases {
        words.extend(["--case".into(), case.clone()]);
    }
    for promise in &request.promises {
        words.extend(["--promise".into(), promise.clone()]);
    }
    if let Some(config) = &args.config {
        words.extend(["--config".into(), config.display().to_string()]);
    }
    if let Some(database) = &args.database {
        words.extend(["--database".into(), database.display().to_string()]);
    }
    words.join(" ")
}

/// What the child run was.
struct Ran {
    run_id: String,
    directory: String,
    exit_code: i32,
}

impl Ran {
    fn with(self, check: &FullCheck) -> FullCheck {
        FullCheck {
            run_id: Some(self.run_id),
            directory: Some(self.directory),
            exit_code: Some(self.exit_code),
            ..check.clone()
        }
    }
}

/// Runs the full check as a normal partial run linked to the screen, and
/// reads its observations (normal protocol).
fn run_child(
    args: &MeasureArgs,
    prepared: &Prepared,
    request: &SelectionRequest,
) -> Result<(Ran, BTreeMap<String, Observation>)> {
    let child_args = MeasureArgs {
        fast: Default::default(),
        selection: Default::default(),
        ..args.clone()
    };
    let mut place = scope::prepare(
        &prepared.tool,
        &prepared.config,
        &options(),
        request.clone(),
        false,
    )?;
    place.parent_run_id = Some(prepared.run_id.clone());
    eprintln!(
        "fast: the full check of {} case(s) runs as {}",
        request.cases.len() + request.promises.len(),
        place.run_id
    );
    let mut partial = None;
    let result = run::measure_place(&child_args, &place, &options(), &mut partial);
    let exit_code = partial
        .as_ref()
        .map_or(i32::from(result.is_err()), |p| p.status.exit_code);
    let observations = read_child(&place.directory, &place, &prepared.project.manifest);
    Ok((
        Ran {
            run_id: place.run_id.clone(),
            directory: place.directory.display().to_string(),
            exit_code,
        },
        observations,
    ))
}

/// The child's observations, by coordinate: its artifacts under the
/// normal protocol (each suite's own Criterion windows).
fn read_child(
    directory: &Path,
    place: &scope::Place,
    manifest: &Value,
) -> BTreeMap<String, Observation> {
    let mut observations = BTreeMap::new();
    for producer in &place.producers {
        let Some(artifact) = std::fs::read(directory.join(producer.artifact))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            continue;
        };
        for observation in observe::artifact(producer.artifact, &artifact, manifest, &|_| {
            observe::CRITERION_SUITE.into()
        }) {
            observations.insert(observation.coordinate(), observation);
        }
    }
    observations
}
