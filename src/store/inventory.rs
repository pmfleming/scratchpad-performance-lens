//! The inventory of a run: every case the project's manifest and benchmark
//! metadata define and every promise the lens's registry rests on them, each
//! case definition content-addressed so later runs compare only equal ones.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// One case as defined when the run started.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CaseDef {
    pub(crate) case_id: String,
    pub(crate) kind: &'static str,
    pub(crate) tool: String,
    pub(crate) suite: Option<String>,
    pub(crate) group: Option<String>,
    pub(crate) parameter: Option<String>,
    pub(crate) budget: Option<f64>,
    pub(crate) metric: Option<String>,
    pub(crate) unit: Option<String>,
    pub(crate) contract: Option<String>,
    pub(crate) policy: String,
    /// Canonical JSON of everything that defines the case.
    pub(crate) definition: String,
}

impl CaseDef {
    pub(crate) fn id(&self) -> String {
        super::sha256_hex(self.definition.as_bytes())
    }
}

/// A promise resting on a case in a role.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PromiseCase {
    pub(crate) promise: String,
    pub(crate) case_id: String,
    pub(crate) role: String,
}

/// Every case and promise of one run's inventory.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Inventory {
    pub(crate) origin: &'static str,
    pub(crate) manifest_sha256: Option<String>,
    pub(crate) metadata_sha256: Option<String>,
    pub(crate) registry: String,
    pub(crate) cases: Vec<CaseDef>,
    pub(crate) promises: Vec<PromiseCase>,
}

impl Inventory {
    /// The hash of its rows.
    pub(crate) fn id(&self) -> String {
        let cases: Vec<(&str, String)> = self
            .cases
            .iter()
            .map(|case| (case.case_id.as_str(), case.id()))
            .collect();
        let promises: Vec<(&str, &str, &str)> = self
            .promises
            .iter()
            .map(|p| (p.promise.as_str(), p.case_id.as_str(), p.role.as_str()))
            .collect();
        super::sha256_hex(
            json!({"origin": self.origin, "registry": self.registry, "cases": cases, "promises": promises})
                .to_string()
                .as_bytes(),
        )
    }
}

/// The files an inventory is read from, relative to the project root.
const MANIFEST: &str = "benches/measurement_manifest.json";
const METADATA: [&str; 2] = [
    "benches/benchmark_targets.json",
    "benches/search_benchmark_targets.json",
];

/// Reads the inventory through `read`, which returns a project file's bytes
/// by its path relative to the project root.
pub(crate) fn read(
    origin: &'static str,
    read: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> Result<Inventory> {
    let manifest_bytes = read(MANIFEST).with_context(|| format!("{MANIFEST} is missing"))?;
    let manifest: Value =
        serde_json::from_slice(&manifest_bytes).with_context(|| format!("parsing {MANIFEST}"))?;
    let metadata_bytes: Vec<u8> = METADATA
        .iter()
        .flat_map(|path| read(path).unwrap_or_default())
        .collect();
    let text = |path: &str| read(path).and_then(|bytes| String::from_utf8(bytes).ok());
    let metadata = crate::shared::benchmark_metadata_from(&text);
    let cases = cases(&manifest, &metadata);
    let promises = promises(&manifest, &cases);
    Ok(Inventory {
        origin,
        manifest_sha256: Some(super::sha256_hex(&manifest_bytes)),
        metadata_sha256: Some(super::sha256_hex(&metadata_bytes)),
        registry: registry_digest(),
        cases,
        promises,
    })
}

/// The registry's content, so an inventory names the registry it used.
fn registry_digest() -> String {
    let references = crate::producers::review::registry_references();
    super::sha256_hex(format!("{references:?}").as_bytes())
}

/// Manifest-level policy every case shares.
fn policy(manifest: &Value) -> String {
    let mut policy = json!({
        "manifest_version": manifest["version"],
        "outcome_contract_version": manifest["outcome_contract_version"],
        "durability_policy_version": manifest["durability_policy"]["version"],
    });
    // A declared decided-failure factor changes what probe cases measure.
    if let Some(factor) = manifest.get("decided_failure_factor") {
        policy["decided_failure_factor"] = factor.clone();
    }
    policy.to_string()
}

fn cases(manifest: &Value, metadata: &std::collections::HashMap<String, Value>) -> Vec<CaseDef> {
    let policy = policy(manifest);
    let mut cases = criterion_cases(manifest, metadata, &policy);
    cases.extend(budget_cases(manifest, &policy));
    cases.sort_by(|left, right| left.case_id.cmp(&right.case_id));
    cases
}

fn object_entries(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

fn criterion_cases(
    manifest: &Value,
    metadata: &std::collections::HashMap<String, Value>,
    policy: &str,
) -> Vec<CaseDef> {
    let mut cases = Vec::new();
    for (suite, groups) in object_entries(&manifest["suites"]) {
        for (group, parameters) in object_entries(groups) {
            let meta = metadata.get(group).cloned().unwrap_or(Value::Null);
            for parameter in parameters.as_array().into_iter().flatten() {
                let parameter = parameter
                    .as_str()
                    .map_or_else(|| parameter.to_string(), str::to_owned);
                let definition = json!({"kind": "criterion", "suite": suite, "group": group,
                    "parameter": parameter, "metadata": crate::selection::marks::without(&meta), "policy": policy});
                cases.push(CaseDef {
                    case_id: format!("criterion/{group}/{parameter}"),
                    kind: "criterion",
                    tool: "criterion".into(),
                    suite: Some(suite.clone()),
                    group: Some(group.clone()),
                    parameter: Some(parameter),
                    budget: crate::shared::authoritative_threshold_ms(&meta),
                    metric: Some("mean_ns".into()),
                    unit: Some("ms".into()),
                    contract: contract(&meta["measurement_contract"]),
                    policy: policy.to_owned(),
                    definition: definition.to_string(),
                });
            }
        }
    }
    cases
}

/// The probe measurements, capacity and resource budgets: one case each.
fn budget_cases(manifest: &Value, policy: &str) -> Vec<CaseDef> {
    let mut cases = Vec::new();
    for kind in ["probe_measurements", "capacity_budgets", "resource_budgets"] {
        for (id, entry) in object_entries(&manifest[kind]) {
            let (tool, budget, metric, unit) = match kind {
                "probe_measurements" => (
                    entry["probe"].as_str().unwrap_or("probe").to_owned(),
                    entry["threshold_ms"].as_f64(),
                    None,
                    Some("ms".to_owned()),
                ),
                "capacity_budgets" => (
                    "capacity_probe".to_owned(),
                    entry["threshold_ms"].as_f64(),
                    None,
                    Some("ms".to_owned()),
                ),
                _ => (
                    "resource_probe".to_owned(),
                    entry["max"].as_f64(),
                    entry["metric"].as_str().map(str::to_owned),
                    entry["unit"].as_str().map(str::to_owned),
                ),
            };
            let definition = json!({"kind": kind, "id": id, "entry": crate::selection::marks::without(entry), "policy": policy});
            cases.push(CaseDef {
                case_id: format!("{kind}/{id}"),
                kind: static_kind(kind),
                tool,
                suite: None,
                group: Some(id.clone()),
                parameter: None,
                budget,
                metric,
                unit,
                contract: contract(&entry["outcome"]),
                policy: policy.to_owned(),
                definition: definition.to_string(),
            });
        }
    }
    cases
}

fn static_kind(kind: &str) -> &'static str {
    match kind {
        "probe_measurements" => "probe_measurements",
        "capacity_budgets" => "capacity_budgets",
        _ => "resource_budgets",
    }
}

fn contract(value: &Value) -> Option<String> {
    (!value.is_null()).then(|| value.to_string())
}

/// The registry's references resolved to inventory cases: a benchmark key
/// is a probe measurement, else every Criterion case of that group. A
/// reference to a case the manifest does not define is left out.
fn promises(manifest: &Value, cases: &[CaseDef]) -> Vec<PromiseCase> {
    let mut by_group: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for case in cases.iter().filter(|case| case.kind == "criterion") {
        if let Some(group) = &case.group {
            by_group.entry(group).or_default().push(&case.case_id);
        }
    }
    let known = |id: &str| cases.iter().any(|case| case.case_id == id);
    let mut promises = Vec::new();
    for (promise, role, kind, key) in crate::producers::review::registry_references() {
        let resolved: Vec<String> = match kind {
            "benchmark" if manifest["probe_measurements"].get(key).is_some() => {
                vec![format!("probe_measurements/{key}")]
            }
            "benchmark" => by_group
                .get(key)
                .map(|ids| ids.iter().map(|id| (*id).to_owned()).collect())
                .unwrap_or_default(),
            kind => vec![format!("{kind}/{key}")],
        };
        promises.extend(
            resolved
                .into_iter()
                .filter(|id| known(id))
                .map(|case_id| PromiseCase {
                    promise: promise.to_owned(),
                    case_id,
                    role: role.clone(),
                }),
        );
    }
    promises.sort();
    promises.dedup();
    promises
}

#[cfg(test)]
mod tests {
    use super::read;
    use serde_json::json;

    fn manifest() -> serde_json::Value {
        json!({
            "version": 3,
            "suites": {"promise_latency": {"tab_reorder_latency": [1000, 10000]},
                       "editor_frames": {"editor_frame_typing": ["steady"]}},
            "probe_measurements": {"search_workflow_all_dispatch": {"probe": "search_workflow_metrics", "threshold_ms": 16}},
            "capacity_budgets": {"tab_count_ceiling": {"threshold_ms": 16, "outcome": {"promise": "tabs"}}},
            "resource_budgets": {"tab_count_resource_tracking": {"metric": "/elapsed_ns", "max": 5, "unit": "ns"}}
        })
    }

    #[test]
    fn cases_are_content_addressed_and_promises_resolve_to_them() {
        let files = |budget: f64| {
            move |path: &str| match path {
                "benches/measurement_manifest.json" => Some(manifest().to_string().into_bytes()),
                "benches/benchmark_targets.json" => Some(
                    json!({"tab_reorder_latency": {"threshold_ms": budget}})
                        .to_string()
                        .into_bytes(),
                ),
                _ => None,
            }
        };
        let first = read("read_at_run_start", &files(16.0)).unwrap();
        let ids: Vec<&str> = first
            .cases
            .iter()
            .map(|case| case.case_id.as_str())
            .collect();
        assert_eq!(
            ids,
            [
                "capacity_budgets/tab_count_ceiling",
                "criterion/editor_frame_typing/steady",
                "criterion/tab_reorder_latency/1000",
                "criterion/tab_reorder_latency/10000",
                "probe_measurements/search_workflow_all_dispatch",
                "resource_budgets/tab_count_resource_tracking",
            ]
        );
        let reorder = &first.cases[2];
        assert_eq!(reorder.budget, Some(16.0));
        assert_eq!(reorder.suite.as_deref(), Some("promise_latency"));
        // The registry's many_tabs promise rests on the Criterion group's cases.
        let tabs: Vec<_> = first
            .promises
            .iter()
            .filter(|p| p.promise == "many_tabs")
            .map(|p| (p.case_id.as_str(), p.role.as_str()))
            .collect();
        assert!(tabs.contains(&("criterion/tab_reorder_latency/1000", "benchmark")));
        assert!(tabs.contains(&("capacity_budgets/tab_count_ceiling", "capacity")));
        // Declaring a decided-failure factor changes every definition.
        let factored = read("read_at_run_start", &|path: &str| {
            let mut manifest = manifest();
            manifest["decided_failure_factor"] = json!(10);
            (path == "benches/measurement_manifest.json")
                .then(|| manifest.to_string().into_bytes())
                .or_else(|| files(16.0)(path))
        })
        .unwrap();
        assert_ne!(factored.cases[0].id(), first.cases[0].id());
        // A changed budget changes that case's definition and the inventory.
        let second = read("read_at_run_start", &files(20.0)).unwrap();
        assert_ne!(second.cases[2].id(), reorder.id());
        assert_eq!(second.cases[0].id(), first.cases[0].id());
        assert_ne!(second.id(), first.id());
        assert_eq!(
            read("read_at_run_start", &files(16.0)).unwrap().id(),
            first.id()
        );
    }
}
