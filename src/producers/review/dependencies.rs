//! What each promise rests on: one model for the review, the run store's
//! inventory and run selection.
//!
//! A promise's review reads (1) the cases the registry requires (benchmark
//! keys, capacity and resource scenarios, and those of its scale targets),
//! (2) the latency rows associated with it by workload family or by an
//! explicit promise mark, which count as available evidence, set its
//! largest latency and feed noise and baseline comparison. The closure of
//! a promise is every inventory case of either kind, so that a run of only
//! that closure gives the promise exactly the review a full run gives it.
use super::registry::{review_scenarios, ReviewScenario};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Frame rows the review attaches to a promise whatever their family: the
/// frame probes' render and scroll rows belong to Large Files.
pub(super) const FRAME_PROMISE: (&str, &[&str]) = (
    "large_files",
    &[
        "ui_render_frame_120hz",
        "editor_scroll_frame_120hz",
        "editor_scroll_event_to_tessellation",
    ],
);

/// The registry's references as `(promise, role, kind, key)`: role is
/// `benchmark`, `capacity`, `resource` or `scale:<target>`, kind is
/// `benchmark` (a probe measurement key or a Criterion group),
/// `capacity_budgets` or `resource_budgets`.
pub(crate) fn references() -> Vec<(&'static str, String, &'static str, &'static str)> {
    let mut references = Vec::new();
    for promise in review_scenarios() {
        let mut add = |role: String, kind, keys: &[&'static str]| {
            for key in keys {
                references.push((promise.id, role.clone(), kind, *key));
            }
        };
        add("benchmark".into(), "benchmark", promise.benchmark_keys);
        add(
            "capacity".into(),
            "capacity_budgets",
            promise.capacity_scenarios,
        );
        add(
            "resource".into(),
            "resource_budgets",
            promise.resource_scenarios,
        );
        for target in promise.scale_targets {
            let role = format!("scale:{}", target.id);
            add(role.clone(), "capacity_budgets", target.capacity_scenarios);
            add(role, "resource_budgets", target.resource_scenarios);
        }
    }
    references
}

/// Every capacity (or resource) scenario some promise needs, for coverage
/// or for scale: what a promise run measures.
pub(crate) fn probe_scenarios(capacity: bool) -> BTreeSet<&'static str> {
    let kind = if capacity {
        "capacity_budgets"
    } else {
        "resource_budgets"
    };
    references()
        .into_iter()
        .filter(|reference| reference.2 == kind)
        .map(|reference| reference.3)
        .collect()
}

/// The promises a gate of `section` belongs to, and the scale targets it
/// proves (as the outcome matrix reports them).
pub(super) fn membership(
    id: &str,
    section: &str,
    definitions: &[ReviewScenario],
) -> (Vec<String>, Vec<Value>) {
    let mut shared = Vec::new();
    let mut scales = Vec::new();
    for p in definitions {
        let required = match section {
            "resource_budgets" => p.resource_scenarios,
            "capacity_budgets" => p.capacity_scenarios,
            _ => p.benchmark_keys,
        };
        let targets: Vec<_> = p
            .scale_targets
            .iter()
            .filter(|t| t.resource_scenarios.contains(&id) || t.capacity_scenarios.contains(&id))
            .collect();
        if required.contains(&id) || !targets.is_empty() {
            shared.push(p.id.to_owned());
        }
        scales.extend(
            targets
                .into_iter()
                .map(|t| json!({"promise":p.id,"id":t.id,"minimum":t.minimum,"unit":t.unit})),
        );
    }
    (shared, scales)
}

/// The promise ids, in registry order.
pub(crate) fn promise_ids() -> Vec<&'static str> {
    review_scenarios().iter().map(|p| p.id).collect()
}

/// One inventory case as the dependency model needs to know it.
pub(crate) struct CaseRef<'a> {
    pub(crate) case_id: &'a str,
    pub(crate) kind: &'a str,
    pub(crate) group: Option<&'a str>,
}

/// For each promise, every inventory case its review reads and why.
pub(crate) fn closures(
    cases: &[CaseRef<'_>],
    manifest: &Value,
    metadata: &HashMap<String, Value>,
) -> BTreeMap<&'static str, BTreeMap<String, String>> {
    let known: BTreeSet<&str> = cases.iter().map(|case| case.case_id).collect();
    let mut by_group: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for case in cases.iter().filter(|case| case.kind == "criterion") {
        if let Some(group) = case.group {
            by_group.entry(group).or_default().push(case.case_id);
        }
    }
    let mut closures: BTreeMap<&'static str, BTreeMap<String, String>> = promise_ids()
        .into_iter()
        .map(|id| (id, BTreeMap::new()))
        .collect();
    for (promise, role, kind, key) in references() {
        let ids = resolve(kind, key, manifest, &by_group);
        let why = format!("{role} {key}");
        add(&mut closures, promise, ids, &known, &why);
    }
    for (promise, ids, why) in by_family(&by_group, metadata) {
        add(&mut closures, promise, ids, &known, &why);
    }
    let (promise, keys) = FRAME_PROMISE;
    for key in keys {
        let ids = resolve("benchmark", key, manifest, &by_group);
        add(
            &mut closures,
            promise,
            ids,
            &known,
            &format!("frame row {key}"),
        );
    }
    closures
}

/// Each promise's Criterion cases by workload family, with why.
fn by_family(
    by_group: &BTreeMap<&str, Vec<&str>>,
    metadata: &HashMap<String, Value>,
) -> Vec<(&'static str, Vec<String>, String)> {
    let mut found = Vec::new();
    for promise in review_scenarios() {
        for (group, ids) in by_group {
            let family = metadata
                .get(*group)
                .and_then(|meta| meta["workload_family"].as_str())
                .filter(|family| promise.families.contains(family));
            if let Some(family) = family {
                let ids = ids.iter().map(|id| (*id).to_owned()).collect();
                found.push((promise.id, ids, format!("family {family}")));
            }
        }
    }
    found
}

/// The inventory cases one registry reference names.
pub(crate) fn resolve(
    kind: &str,
    key: &str,
    manifest: &Value,
    by_group: &BTreeMap<&str, Vec<&str>>,
) -> Vec<String> {
    match kind {
        "benchmark" if manifest["probe_measurements"].get(key).is_some() => {
            vec![format!("probe_measurements/{key}")]
        }
        "benchmark" => by_group
            .get(key)
            .map(|ids| ids.iter().map(|id| (*id).to_owned()).collect())
            .unwrap_or_default(),
        kind => vec![format!("{kind}/{key}")],
    }
}

/// Adds `ids` the inventory knows to a promise's closure, keeping the first
/// reason a case was added for.
fn add(
    closures: &mut BTreeMap<&'static str, BTreeMap<String, String>>,
    promise: &'static str,
    ids: Vec<String>,
    known: &BTreeSet<&str>,
    why: &str,
) {
    let closure = closures.entry(promise).or_default();
    for id in ids.into_iter().filter(|id| known.contains(id.as_str())) {
        closure.entry(id).or_insert_with(|| why.to_owned());
    }
}

/// A gate: one row of the outcome matrix (a capacity, resource or probe
/// measurement budget with a declared outcome), or a Criterion group a
/// promise requires, with the inventory cases that measure it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Gate {
    pub(crate) id: String,
    pub(crate) cases: Vec<String>,
}

/// Every gate of a manifest, in id order.
pub(crate) fn gates(cases: &[CaseRef<'_>], manifest: &Value) -> Vec<Gate> {
    let mut gates = outcome_gates(cases, manifest);
    gates.extend(criterion_gates(cases, manifest));
    gates.sort_by(|left, right| left.id.cmp(&right.id));
    gates
}

/// The outcome matrix's rows: budgets with a declared outcome.
fn outcome_gates(cases: &[CaseRef<'_>], manifest: &Value) -> Vec<Gate> {
    let mut gates = Vec::new();
    for section in crate::outcomes::SECTIONS {
        for (id, budget) in manifest[section].as_object().into_iter().flatten() {
            let case = format!("{section}/{id}");
            if budget.get("outcome").is_some() && cases.iter().any(|c| c.case_id == case) {
                gates.push(Gate {
                    id: case.clone(),
                    cases: vec![case],
                });
            }
        }
    }
    gates
}

/// The Criterion groups a promise requires, each with its cases.
fn criterion_gates(cases: &[CaseRef<'_>], manifest: &Value) -> Vec<Gate> {
    let groups: BTreeSet<&str> = references()
        .into_iter()
        .filter(|reference| {
            reference.2 == "benchmark" && manifest["probe_measurements"].get(reference.3).is_none()
        })
        .map(|reference| reference.3)
        .collect();
    groups
        .into_iter()
        .filter_map(|group| {
            let cases: Vec<String> = cases
                .iter()
                .filter(|case| case.kind == "criterion" && case.group == Some(group))
                .map(|case| case.case_id.to_owned())
                .collect();
            (!cases.is_empty()).then(|| Gate {
                id: format!("criterion/{group}"),
                cases,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{closures, gates, CaseRef};
    use serde_json::json;

    fn case<'a>(case_id: &'a str, kind: &'a str, group: &'a str) -> CaseRef<'a> {
        CaseRef {
            case_id,
            kind,
            group: Some(group),
        }
    }

    #[test]
    fn a_closure_holds_required_family_and_frame_cases_and_gates_name_their_cases() {
        let cases = [
            case(
                "criterion/tab_reorder_latency/1000",
                "criterion",
                "tab_reorder_latency",
            ),
            case(
                "criterion/tab_reorder_latency/10000",
                "criterion",
                "tab_reorder_latency",
            ),
            case(
                "criterion/scroll_stress_latency/1",
                "criterion",
                "scroll_stress_latency",
            ),
            case(
                "capacity_budgets/tab_count_ceiling",
                "capacity_budgets",
                "tab_count_ceiling",
            ),
            case(
                "probe_measurements/editor_scroll_frame_120hz",
                "probe_measurements",
                "editor_scroll_frame_120hz",
            ),
        ];
        let manifest = json!({
            "probe_measurements": {"editor_scroll_frame_120hz": {"probe": "frame_metrics", "outcome": {}}},
            "capacity_budgets": {"tab_count_ceiling": {"outcome": {}}, "unmeasured": {"outcome": {}}},
        });
        let metadata = [(
            "scroll_stress_latency".to_owned(),
            json!({"workload_family": "scroll"}),
        )]
        .into();
        let closures = closures(&cases, &manifest, &metadata);
        let tabs: Vec<_> = closures["many_tabs"].keys().map(String::as_str).collect();
        assert_eq!(
            tabs,
            [
                "capacity_budgets/tab_count_ceiling",
                "criterion/tab_reorder_latency/1000",
                "criterion/tab_reorder_latency/10000",
            ]
        );
        let large = &closures["large_files"];
        assert_eq!(large["criterion/scroll_stress_latency/1"], "family scroll");
        assert_eq!(
            large["probe_measurements/editor_scroll_frame_120hz"],
            "benchmark editor_scroll_frame_120hz"
        );
        assert!(closures["many_views"].is_empty());
        let ids: Vec<_> = gates(&cases, &manifest)
            .into_iter()
            .map(|gate| (gate.id, gate.cases.len()))
            .collect();
        assert_eq!(
            ids,
            [
                ("capacity_budgets/tab_count_ceiling".to_owned(), 1),
                ("criterion/tab_reorder_latency".to_owned(), 2),
                ("probe_measurements/editor_scroll_frame_120hz".to_owned(), 1),
            ]
        );
    }
}
