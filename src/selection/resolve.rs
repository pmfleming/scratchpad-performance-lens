//! A selection request resolved to one disposition per inventory case.
//!
//! Several values of one flag are a union; different flags intersect; the
//! result is limited to what the tool measures in a full run, then
//! `--exclude-gate` removes. Every value must name something that exists.
//! A case that runs only together with others (a fixture group, a producer
//! that runs whole) brings them along, so that it is measured exactly as in
//! a full run.
use super::marks::Marks;
use super::usage;
use crate::artifacts::selection_plan::{RunKind, SelectionRequest};
use crate::producers::review::dependencies::{self, CaseRef, Gate};
use crate::store::inventory::Inventory;
use crate::store::record::Disposition;
use crate::store::selection::{dispositions, measures, Used};
use anyhow::Result;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// What a request is resolved against.
pub(crate) struct Inputs<'a> {
    pub(crate) inventory: &'a Inventory,
    pub(crate) manifest: &'a Value,
    pub(crate) metadata: &'a HashMap<String, Value>,
    pub(crate) used: &'a [Used],
    pub(crate) marks: &'a Marks,
}

/// A resolved selection.
pub(crate) struct Resolution {
    pub(crate) kind: RunKind,
    /// One per inventory case, in inventory order.
    pub(crate) dispositions: Vec<Disposition>,
    /// The cases the tool measures in a full run.
    pub(crate) required: BTreeSet<String>,
    /// The promises the run evaluates; the others are `not_evaluated`.
    pub(crate) evaluated: BTreeSet<String>,
    pub(crate) closures: BTreeMap<&'static str, BTreeMap<String, String>>,
    pub(crate) gates: Vec<Gate>,
}

impl Resolution {
    /// The cases the run measures: selected and controls.
    pub(crate) fn measured(&self) -> BTreeSet<&str> {
        self.dispositions
            .iter()
            .filter(|d| d.selected)
            .map(|d| d.case_id.as_str())
            .collect()
    }

    /// The gates the tool measures in a full run, each with whether every
    /// such case of it runs.
    pub(crate) fn gate_runs(&self) -> Vec<(&str, bool)> {
        let measured = self.measured();
        self.gates
            .iter()
            .filter_map(|gate| {
                let needed: Vec<&String> = gate
                    .cases
                    .iter()
                    .filter(|case| self.required.contains(*case))
                    .collect();
                (!needed.is_empty()).then(|| {
                    let run = needed.iter().all(|case| measured.contains(case.as_str()));
                    (gate.id.as_str(), run)
                })
            })
            .collect()
    }
}

/// Case id to the reason it was chosen.
type Chosen = BTreeMap<String, String>;

pub(crate) fn resolve(inputs: &Inputs<'_>, request: &SelectionRequest) -> Result<Resolution> {
    duplicates(request)?;
    let unfiltered = dispositions(inputs.inventory, inputs.used, &[]);
    let mut resolution = full(inputs, &unfiltered);
    if !request.scenarios.is_empty() {
        if filtered(request) {
            return Err(usage("--scenario cannot be combined with selection flags"));
        }
        // Today's narrowing of one probe tool, recorded as a partial run.
        resolution.dispositions = dispositions(inputs.inventory, inputs.used, &request.scenarios);
        resolution.kind = RunKind::Partial;
        resolution.evaluated.clear();
        return Ok(resolution);
    }
    if !filtered(request) {
        return Ok(resolution);
    }
    let (chosen, excluded) = choose(inputs, request, &resolution)?;
    let chosen = expand(inputs, &unfiltered, chosen, &excluded)?;
    narrow(&mut resolution, inputs, unfiltered, &chosen);
    if resolution.kind == RunKind::Partial {
        resolution.evaluated = evaluated(request, &resolution, &chosen);
    }
    Ok(resolution)
}

/// The resolution of a full run of the tool.
fn full(inputs: &Inputs<'_>, unfiltered: &[Disposition]) -> Resolution {
    let refs = case_refs(inputs.inventory);
    Resolution {
        kind: RunKind::Full,
        required: unfiltered
            .iter()
            .filter(|d| d.selected)
            .map(|d| d.case_id.clone())
            .collect(),
        dispositions: unfiltered.to_vec(),
        evaluated: dependencies::promise_ids()
            .into_iter()
            .map(str::to_owned)
            .collect(),
        closures: dependencies::closures(&refs, inputs.manifest, inputs.metadata),
        gates: dependencies::gates(&refs, inputs.manifest),
    }
}

/// Narrows a full resolution to `chosen`: its kind (full when it chose every
/// case), the controls a partial run adds, and every case's disposition.
fn narrow(
    resolution: &mut Resolution,
    inputs: &Inputs<'_>,
    unfiltered: Vec<Disposition>,
    chosen: &Chosen,
) {
    resolution.kind = if chosen.len() == resolution.required.len() {
        RunKind::Full
    } else {
        RunKind::Partial
    };
    let controls: BTreeSet<String> = match resolution.kind {
        RunKind::Full => BTreeSet::new(),
        RunKind::Partial => inputs
            .marks
            .controls
            .iter()
            .filter(|case| resolution.required.contains(*case) && !chosen.contains_key(*case))
            .cloned()
            .collect(),
    };
    resolution.dispositions = unfiltered
        .into_iter()
        .map(|base| disposition(base, chosen, &controls, &resolution.required))
        .collect();
}

/// Whether the request narrows the run at all.
pub(crate) fn filtered(request: &SelectionRequest) -> bool {
    [
        &request.promises,
        &request.gates,
        &request.exclude_gates,
        &request.tags,
        &request.tools,
        &request.benches,
        &request.cases,
    ]
    .iter()
    .any(|values| !values.is_empty())
}

fn duplicates(request: &SelectionRequest) -> Result<()> {
    given_once(&[
        ("--promise", &request.promises),
        ("--gate", &request.gates),
        ("--exclude-gate", &request.exclude_gates),
        ("--tag", &request.tags),
        ("--tool", &request.tools),
        ("--bench", &request.benches),
        ("--case", &request.cases),
        ("--scenario", &request.scenarios),
    ])
}

/// A usage error for the first value given twice to one of `flags`.
pub(crate) fn given_once(flags: &[(&str, &Vec<String>)]) -> Result<()> {
    for (flag, values) in flags {
        let mut seen = BTreeSet::new();
        if let Some(twice) = values.iter().find(|value| !seen.insert(*value)) {
            return Err(usage(format!("{flag} {twice} is given twice")));
        }
    }
    Ok(())
}

fn case_refs(inventory: &Inventory) -> Vec<CaseRef<'_>> {
    inventory
        .cases
        .iter()
        .map(|case| CaseRef {
            case_id: &case.case_id,
            kind: case.kind,
            group: case.group.as_deref(),
        })
        .collect()
}

/// The intersection of every flag kind given, within what the tool
/// measures, less the excluded gates' cases.
fn choose(
    inputs: &Inputs<'_>,
    request: &SelectionRequest,
    resolution: &Resolution,
) -> Result<(Chosen, BTreeSet<String>)> {
    let sets = [
        by_promise(&request.promises, &resolution.closures)?,
        by_gate(&request.gates, &resolution.gates)?,
        by_tag(&request.tags, inputs.marks)?,
        by_case(&request.cases, inputs.inventory)?,
        by_tool(&request.tools, inputs)?,
        by_bench(&request.benches, inputs.inventory)?,
    ];
    let mut chosen: Option<Chosen> = None;
    for set in sets.into_iter().flatten() {
        chosen = Some(match chosen {
            None => set,
            Some(mut kept) => {
                kept.retain(|case, _| set.contains_key(case));
                kept
            }
        });
    }
    let mut chosen = chosen.unwrap_or_default();
    chosen.retain(|case, _| resolution.required.contains(case));
    if chosen.is_empty() {
        return Err(usage(
            "the selection is empty: no case the tool measures matches every flag given",
        ));
    }
    let excluded: BTreeSet<String> = by_gate(&request.exclude_gates, &resolution.gates)?
        .unwrap_or_default()
        .into_keys()
        .collect();
    chosen.retain(|case, _| !excluded.contains(case));
    if chosen.is_empty() {
        return Err(usage(
            "the selection is empty once --exclude-gate removes its gates",
        ));
    }
    Ok((chosen, excluded))
}

/// The union over `values` of what `find` resolves each to; `None` when the
/// flag was not given. A value resolving to nothing is a usage error.
fn union(
    values: &[String],
    mut find: impl FnMut(&str) -> Result<Chosen>,
) -> Result<Option<Chosen>> {
    if values.is_empty() {
        return Ok(None);
    }
    let mut all = Chosen::new();
    for value in values {
        for (case, reason) in find(value)? {
            all.entry(case).or_insert(reason);
        }
    }
    Ok(Some(all))
}

fn by_promise(
    values: &[String],
    closures: &BTreeMap<&'static str, BTreeMap<String, String>>,
) -> Result<Option<Chosen>> {
    union(values, |value| {
        let closure = closures.get(value).ok_or_else(|| {
            let known: Vec<_> = closures.keys().copied().collect();
            usage(format!(
                "unknown promise {value} (known: {})",
                known.join(", ")
            ))
        })?;
        Ok(closure
            .iter()
            .map(|(case, why)| (case.clone(), format!("promise {value}: {why}")))
            .collect())
    })
}

fn by_gate(values: &[String], gates: &[Gate]) -> Result<Option<Chosen>> {
    union(values, |value| {
        let gate = gates
            .iter()
            .find(|gate| gate.id == value)
            .ok_or_else(|| usage(format!("unknown gate {value}")))?;
        Ok(gate
            .cases
            .iter()
            .map(|case| (case.clone(), format!("gate {value}")))
            .collect())
    })
}

fn by_tag(values: &[String], marks: &Marks) -> Result<Option<Chosen>> {
    union(values, |value| {
        let cases = marks.tagged(value);
        if cases.is_empty() {
            return Err(usage(format!("no case of the project carries tag {value}")));
        }
        Ok(cases
            .into_iter()
            .map(|case| (case, format!("tag {value}")))
            .collect())
    })
}

/// An exact case: its inventory id, or a Criterion id (`group/parameter`)
/// or a probe scenario id that names exactly one case.
fn by_case(values: &[String], inventory: &Inventory) -> Result<Option<Chosen>> {
    union(values, |value| {
        let candidates: Vec<String> = [
            value.to_owned(),
            format!("criterion/{value}"),
            format!("capacity_budgets/{value}"),
            format!("resource_budgets/{value}"),
            format!("probe_measurements/{value}"),
        ]
        .into_iter()
        .filter(|id| inventory.cases.iter().any(|case| case.case_id == *id))
        .collect();
        match candidates.as_slice() {
            [one] => Ok(Chosen::from([(one.clone(), format!("case {value}"))])),
            [] => Err(usage(format!("unknown case {value}"))),
            many => Err(usage(format!(
                "case {value} is ambiguous: {}",
                many.join(", ")
            ))),
        }
    })
}

fn by_tool(values: &[String], inputs: &Inputs<'_>) -> Result<Option<Chosen>> {
    union(values, |value| {
        let used = inputs
            .used
            .iter()
            .find(|used| used.producer.tool == value)
            .ok_or_else(|| usage(format!("--tool {value} is not a producer of this run")))?;
        let cases: Chosen = inputs
            .inventory
            .cases
            .iter()
            .filter(|case| measures(&used.producer, case))
            .map(|case| (case.case_id.clone(), format!("tool {value}")))
            .collect();
        if cases.is_empty() {
            return Err(usage(format!("--tool {value} measures no inventory case")));
        }
        Ok(cases)
    })
}

fn by_bench(values: &[String], inventory: &Inventory) -> Result<Option<Chosen>> {
    union(values, |value| {
        let cases: Chosen = inventory
            .cases
            .iter()
            .filter(|case| case.suite.as_deref() == Some(value))
            .map(|case| (case.case_id.clone(), format!("bench {value}")))
            .collect();
        if cases.is_empty() {
            return Err(usage(format!("unknown Criterion suite {value}")));
        }
        Ok(cases)
    })
}

/// Adds what every chosen case runs with: the rest of its fixture group
/// (shared state, fixed order) and, for a producer that cannot run part of
/// its cases, the producer's other cases.
fn expand(
    inputs: &Inputs<'_>,
    unfiltered: &[Disposition],
    mut chosen: Chosen,
    excluded: &BTreeSet<String>,
) -> Result<Chosen> {
    let added = companions(inputs, unfiltered, &chosen);
    for (case, reason) in added {
        if excluded.contains(&case) && !chosen.contains_key(&case) {
            return Err(usage(format!(
                "{case} cannot be excluded: {reason} with a selected case"
            )));
        }
        chosen.entry(case).or_insert(reason);
    }
    Ok(chosen)
}

/// Every case a chosen case runs with, and why.
fn companions(inputs: &Inputs<'_>, unfiltered: &[Disposition], chosen: &Chosen) -> Chosen {
    let producer_of: BTreeMap<&str, &str> = unfiltered
        .iter()
        .filter(|d| d.selected)
        .filter_map(|d| Some((d.case_id.as_str(), d.producer.as_deref()?)))
        .collect();
    let whole: BTreeSet<&str> = inputs
        .used
        .iter()
        .filter(|used| runs_whole(&used.producer))
        .map(|used| used.producer.tool)
        .collect();
    let groups = fixture_groups(inputs.manifest);
    let mut added = Chosen::new();
    for case in chosen.keys() {
        if let Some(tool) = producer_of
            .get(case.as_str())
            .filter(|t| whole.contains(*t))
        {
            let reason = format!("{tool} runs all its cases together");
            added.extend(cases_where(&producer_of, |_, by| by == *tool, &reason));
        }
        if let Some((group, members)) = groups.get(case) {
            let reason = format!("fixture group {group} runs whole, in order");
            added.extend(cases_where(
                &producer_of,
                |id, _| members.iter().any(|m| m == id),
                &reason,
            ));
        }
    }
    added
}

/// The cases the tool measures that `keep` (case, producer) accepts, each with `reason`.
fn cases_where(
    producer_of: &BTreeMap<&str, &str>,
    keep: impl Fn(&str, &str) -> bool,
    reason: &str,
) -> Chosen {
    producer_of
        .iter()
        .filter(|(id, by)| keep(id, by))
        .map(|(id, _)| ((*id).to_owned(), reason.to_owned()))
        .collect()
}

/// A probe producer whose launches cannot be narrowed to some of its cases
/// (capacity and resource probes take `--scenario`; Criterion suites take
/// exact ids).
fn runs_whole(producer: &crate::store::selection::Producer) -> bool {
    !producer.probes.is_empty()
        && !producer
            .probes
            .iter()
            .any(|probe| matches!(*probe, "capacity_probe" | "resource_probe"))
}

/// Each grouped probe scenario's case, with its group's id and every
/// member's case, in declared order.
pub(crate) fn fixture_groups(manifest: &Value) -> BTreeMap<String, (String, Vec<String>)> {
    let mut groups = BTreeMap::new();
    for (bin, kind) in [
        ("capacity_probe", "capacity_budgets"),
        ("resource_probe", "resource_budgets"),
    ] {
        for group in manifest["probe_fixture_groups"][bin]
            .as_array()
            .into_iter()
            .flatten()
        {
            let id = group["id"].as_str().unwrap_or_default().to_owned();
            let members: Vec<String> = group["scenarios"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|scenario| format!("{kind}/{scenario}"))
                .collect();
            for member in &members {
                groups.insert(member.clone(), (id.clone(), members.clone()));
            }
        }
    }
    groups
}

fn disposition(
    base: Disposition,
    chosen: &Chosen,
    controls: &BTreeSet<String>,
    required: &BTreeSet<String>,
) -> Disposition {
    let (selected, control, reason) = if let Some(reason) = chosen.get(&base.case_id) {
        (true, false, reason.clone())
    } else if controls.contains(&base.case_id) {
        (true, true, "a control the project declares".to_owned())
    } else if required.contains(&base.case_id) {
        (false, false, "not selected by the request".to_owned())
    } else {
        return base;
    };
    Disposition {
        selected,
        control,
        reason,
        ..base
    }
}

/// The requested promises whose every closure case the tool measures is
/// chosen. A gate or case chosen on its own completes no promise.
fn evaluated(
    request: &SelectionRequest,
    resolution: &Resolution,
    chosen: &Chosen,
) -> BTreeSet<String> {
    request
        .promises
        .iter()
        .filter(|promise| {
            resolution
                .closures
                .get(promise.as_str())
                .is_some_and(|closure| {
                    closure
                        .keys()
                        .filter(|case| resolution.required.contains(*case))
                        .all(|case| chosen.contains_key(case))
                })
        })
        .cloned()
        .collect()
}
