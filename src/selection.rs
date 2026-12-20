//! Run selection: which inventory cases a run measures, decided before it
//! builds or launches anything, and what that means for the run (full or
//! partial, which producers run, which promises it can evaluate).
pub(crate) mod active;
pub(crate) mod history;
pub(crate) mod marks;
mod render;
pub(crate) mod resolve;

use crate::artifacts::selection_plan::{
    CaseDisposition, CaseSelection, ControlsPlan, ExpectedTime, GateSelection, PlannedBuilds,
    PlannedLaunch, PromiseSelection, RunKind, SelectionPlan, SelectionRequest, SCHEMA_VERSION,
};
use crate::store::inventory::Inventory;
use crate::store::record::Disposition;
use crate::store::selection::{measures, Used};
use anyhow::Result;
use marks::Marks;
use resolve::Resolution;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

pub(crate) use render::text;

/// A usage or configuration error: the run stops before it builds or
/// launches anything and exits with status 2.
#[derive(Debug)]
pub(crate) struct Usage(pub(crate) String);

impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Usage {}

pub(crate) fn usage(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Usage(message.into()))
}

/// The project's inventory, as the run reads it at its start.
pub(crate) struct Project {
    pub(crate) manifest: Value,
    pub(crate) metadata: HashMap<String, Value>,
    pub(crate) inventory: Inventory,
    pub(crate) marks: Marks,
}

impl Project {
    pub(crate) fn read(root: &Path) -> Result<Self> {
        let read = |path: &str| std::fs::read(root.join(path)).ok();
        let inventory = crate::store::inventory::read("read_at_run_start", &read)
            .map_err(|error| usage(format!("{error:#}")))?;
        let manifest: Value =
            serde_json::from_slice(&read("benches/measurement_manifest.json").unwrap_or_default())
                .map_err(|error| usage(format!("benches/measurement_manifest.json: {error}")))?;
        let metadata = crate::shared::load_benchmark_metadata(root);
        let marks = Marks::read(&inventory, &manifest, &metadata)
            .map_err(|error| usage(format!("{error:#}")))?;
        Ok(Self {
            manifest,
            metadata,
            inventory,
            marks,
        })
    }
}

/// A producer of the run's tool, as selection needs it.
pub(crate) struct ToolProducer {
    pub(crate) used: Used,
    /// It reports over other producers' artifacts and measures nothing.
    pub(crate) reports: bool,
}

/// A selection resolved for a run: the plan, the resolution behind it and
/// which of the tool's producers run.
pub(crate) struct Selected {
    pub(crate) plan: SelectionPlan,
    pub(crate) resolution: Resolution,
    /// Indexes into the tool's producers, in order.
    pub(crate) running: Vec<usize>,
}

/// Resolves `request` for `tool` and plans the run; nothing is built,
/// launched or measured. The expected time is left for [`with_history`].
pub(crate) fn select(
    tool: &str,
    project: &Project,
    producers: &[ToolProducer],
    request: &SelectionRequest,
    skip_bench: bool,
) -> Result<Selected> {
    let used: Vec<Used> = producers.iter().map(|p| p.used.clone()).collect();
    let inputs = resolve::Inputs {
        inventory: &project.inventory,
        manifest: &project.manifest,
        metadata: &project.metadata,
        used: &used,
        marks: &project.marks,
    };
    let resolution = resolve::resolve(&inputs, request)?;
    let running = running(project, producers, &resolution, request);
    let plan = SelectionPlan {
        schema_version: SCHEMA_VERSION,
        tool: tool.to_owned(),
        kind: resolution.kind,
        request: request.clone(),
        digest: digest(tool, &project.inventory, &resolution),
        inventory_id: project.inventory.id(),
        gates_run: resolution
            .gate_runs()
            .iter()
            .filter(|(_, run)| *run)
            .count(),
        gates_total: resolution.gate_runs().len(),
        cases_required: resolution.required.len(),
        cases_selected: count(&resolution, |d| d.selected && !d.control),
        cases_control: count(&resolution, |d| d.control),
        promises: promises(&resolution),
        gates: resolution
            .gate_runs()
            .into_iter()
            .map(|(id, run)| GateSelection {
                id: id.to_owned(),
                run,
            })
            .collect(),
        cases: cases(&resolution),
        producers: running
            .iter()
            .map(|index| producers[*index].used.producer.tool.to_owned())
            .collect(),
        builds: builds(project, producers, &running, &resolution, skip_bench),
        launches: launches(project, producers, &running, &resolution, skip_bench),
        controls: controls(project, &resolution),
        expected: ExpectedTime::default(),
    };
    Ok(Selected {
        plan,
        resolution,
        running,
    })
}

/// Fills in the plan's expected time from the store's history.
pub(crate) fn with_history(
    selected: &mut Selected,
    project: &Project,
    producers: &[ToolProducer],
    store: Option<&crate::store::Store>,
    root: &Path,
) {
    let measured = selected.resolution.measured();
    let asked: Vec<history::Asked<'_>> = selected
        .running
        .iter()
        .map(|index| {
            let producer = &producers[*index].used.producer;
            let granular = granularity(producer);
            let cases = if granular == history::Granularity::Whole {
                Vec::new()
            } else {
                project
                    .inventory
                    .cases
                    .iter()
                    .filter(|case| measured.contains(case.case_id.as_str()))
                    .filter(|case| measures(producer, case))
                    .map(|case| case.case_id.clone())
                    .collect()
            };
            history::Asked {
                tool: producer.tool,
                granular,
                cases,
            }
        })
        .collect();
    let project_id = crate::store::project::identify(root).project_id;
    let host = crate::store::host::Host::current().name;
    selected.plan.expected = history::expected(store, &project_id, host.as_deref(), &asked);
}

fn granularity(producer: &crate::store::selection::Producer) -> history::Granularity {
    if producer
        .probes
        .iter()
        .any(|probe| matches!(*probe, "capacity_probe" | "resource_probe"))
    {
        history::Granularity::Probe
    } else if !producer.benchmarks.is_empty() && producer.tool != "search" {
        history::Granularity::Criterion
    } else {
        history::Granularity::Whole
    }
}

fn count(resolution: &Resolution, keep: impl Fn(&Disposition) -> bool) -> usize {
    resolution.dispositions.iter().filter(|d| keep(d)).count()
}

/// The producers that run: all of a full run's; in a partial run those
/// that measure a measured case, and the reports when anything is measured.
fn running(
    project: &Project,
    producers: &[ToolProducer],
    resolution: &Resolution,
    request: &SelectionRequest,
) -> Vec<usize> {
    if resolution.kind == RunKind::Full || !request.scenarios.is_empty() {
        return (0..producers.len()).collect();
    }
    let measured = resolution.measured();
    let measuring: Vec<bool> = producers
        .iter()
        .map(|p| {
            project.inventory.cases.iter().any(|case| {
                measured.contains(case.case_id.as_str()) && measures(&p.used.producer, case)
            })
        })
        .collect();
    let any = measuring.iter().any(|m| *m);
    (0..producers.len())
        .filter(|index| measuring[*index] || (any && producers[*index].reports))
        .collect()
}

/// SHA-256 of the tool, the inventory and every case's disposition.
fn digest(tool: &str, inventory: &Inventory, resolution: &Resolution) -> String {
    let cases: Vec<(&str, &str)> = resolution
        .dispositions
        .iter()
        .map(|d| (d.case_id.as_str(), disposition_name(d)))
        .collect();
    let canonical = json!({"tool": tool, "inventory": inventory.id(), "kind": resolution.kind,
        "evaluated": resolution.evaluated, "cases": cases});
    crate::store::sha256_hex(canonical.to_string().as_bytes())
}

fn disposition_name(d: &Disposition) -> &'static str {
    match (d.selected, d.control) {
        (true, true) => "control",
        (true, false) => "selected",
        _ => "not_selected",
    }
}

fn promises(resolution: &Resolution) -> Vec<PromiseSelection> {
    let measured = resolution.measured();
    resolution
        .closures
        .iter()
        .map(|(id, closure)| {
            let needed: Vec<&String> = closure
                .keys()
                .filter(|case| resolution.required.contains(*case))
                .collect();
            PromiseSelection {
                id: (*id).to_owned(),
                evaluated: resolution.evaluated.contains(*id),
                closure_cases: needed.len(),
                selected_cases: needed
                    .iter()
                    .filter(|case| measured.contains(case.as_str()))
                    .count(),
            }
        })
        .collect()
}

fn cases(resolution: &Resolution) -> Vec<CaseSelection> {
    resolution
        .dispositions
        .iter()
        .map(|d| CaseSelection {
            case_id: d.case_id.clone(),
            disposition: match disposition_name(d) {
                "control" => CaseDisposition::Control,
                "selected" => CaseDisposition::Selected,
                _ => CaseDisposition::NotSelected,
            },
            reason: d.reason.clone(),
            producer: d.producer.clone(),
        })
        .collect()
}

/// Measured Criterion cases by suite.
fn criterion_by_suite(project: &Project, resolution: &Resolution) -> BTreeMap<String, Vec<String>> {
    let measured = resolution.measured();
    let mut suites: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for case in &project.inventory.cases {
        if let (Some(suite), true) = (&case.suite, measured.contains(case.case_id.as_str())) {
            suites
                .entry(suite.clone())
                .or_default()
                .push(case.case_id.clone());
        }
    }
    suites
}

fn builds(
    project: &Project,
    producers: &[ToolProducer],
    running: &[usize],
    resolution: &Resolution,
    skip_bench: bool,
) -> PlannedBuilds {
    let mut probes = BTreeSet::new();
    let mut benches = BTreeSet::new();
    let measured_suites = criterion_by_suite(project, resolution);
    for producer in running.iter().map(|index| &producers[*index].used.producer) {
        probes.extend(producer.probes.iter().map(|probe| (*probe).to_owned()));
        if skip_bench {
            continue;
        }
        benches.extend(
            producer
                .benchmarks
                .iter()
                .filter(|suite| {
                    resolution.kind == RunKind::Full || measured_suites.contains_key(**suite)
                })
                .map(|suite| (*suite).to_owned()),
        );
    }
    PlannedBuilds {
        probes: probes.into_iter().collect(),
        benches: benches.into_iter().collect(),
    }
}

/// The launches the plan can name: one per suite and per probe group.
fn launches(
    project: &Project,
    producers: &[ToolProducer],
    running: &[usize],
    resolution: &Resolution,
    skip_bench: bool,
) -> Vec<PlannedLaunch> {
    let measured = resolution.measured();
    let groups = resolve::fixture_groups(&project.manifest);
    let mut launches = Vec::new();
    let mut suites_done = BTreeSet::new();
    for producer in running.iter().map(|index| &producers[*index].used.producer) {
        let cases: Vec<&crate::store::inventory::CaseDef> = project
            .inventory
            .cases
            .iter()
            .filter(|case| measured.contains(case.case_id.as_str()) && measures(producer, case))
            .collect();
        for case in &cases {
            let launched_before = case
                .suite
                .as_deref()
                .is_some_and(|suite| suites_done.contains(suite));
            let (executable, members) = match (&case.suite, groups.get(&case.case_id)) {
                (Some(_), _) if skip_bench || launched_before => continue,
                (Some(suite), _) => (suite.clone(), vec![case.case_id.clone()]),
                (None, Some((_, members))) => (case.tool.clone(), members.clone()),
                (None, None) => (case.tool.clone(), vec![case.case_id.clone()]),
            };
            let shared = case.suite.is_some() || runs_whole(producer);
            add_launch(&mut launches, producer.tool, executable, members, shared);
        }
        suites_done.extend(producer.benchmarks.iter().copied());
    }
    launches
}

fn runs_whole(producer: &crate::store::selection::Producer) -> bool {
    granularity(producer) == history::Granularity::Whole
}

/// Adds `cases` to the launch of `executable` by `producer` (`shared`: one
/// launch holds every case of the executable), or as a new launch.
fn add_launch(
    launches: &mut Vec<PlannedLaunch>,
    producer: &str,
    executable: String,
    cases: Vec<String>,
    shared: bool,
) {
    let existing = launches
        .iter_mut()
        .find(|launch| launch.executable == executable && (shared || launch.cases == cases));
    match existing {
        Some(launch) if shared => {
            for case in cases {
                if !launch.cases.contains(&case) {
                    launch.cases.push(case);
                }
            }
        }
        Some(_) => {}
        None => launches.push(PlannedLaunch {
            producer: producer.to_owned(),
            executable,
            cases,
        }),
    }
}

fn controls(project: &Project, resolution: &Resolution) -> ControlsPlan {
    let declared: Vec<String> = project.marks.controls.iter().cloned().collect();
    let added = count(resolution, |d| d.control);
    let note = if declared.is_empty() {
        "the project declares no control cases".to_owned()
    } else if resolution.kind == RunKind::Full {
        "a full run adds no controls".to_owned()
    } else {
        format!(
            "{added} of {} declared controls run beside the selection",
            declared.len()
        )
    };
    ControlsPlan { declared, note }
}
