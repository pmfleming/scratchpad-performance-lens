//! The gates the lens was reviewed against (the cycle-25 inventory) must stay
//! declared in the project exactly as frozen. The project may add gates,
//! suites, parameters and scenarios: the lens's registry check
//! (`splens validate`) decides whether it can use them. Removing or editing
//! a frozen gate needs a reviewed inventory revision.
use serde_json::Value;
use std::path::PathBuf;

/// Fields that mark a case for selection (`tags`, `control`,
/// `control_parameters`) and outcome descriptions; neither changes a gate.
const NOT_GATE_FIELDS: [&str; 4] = ["outcome", "tags", "control", "control_parameters"];

fn without_descriptions(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for field in NOT_GATE_FIELDS {
                fields.remove(field);
            }
            for child in fields.values_mut() {
                without_descriptions(child);
            }
        }
        Value::Array(children) => children.iter_mut().for_each(without_descriptions),
        _ => {}
    }
}

/// Where the project may add: the file itself and, in the manifest, each
/// section and each suite (new gates, suites and groups).
fn open(manifest: bool, path: &[String]) -> bool {
    path.is_empty() || (manifest && (path.len() == 1 || (path[0] == "suites" && path.len() == 2)))
}

/// Lists that may grow: a probe's scenarios and a Criterion group's parameters.
fn growing(manifest: bool, path: &[String]) -> bool {
    manifest
        && ((path[0] == "probes" && path.len() == 2) || (path[0] == "suites" && path.len() == 3))
}

/// Every way `actual` drops or changes what `expected` froze.
fn drift(manifest: bool, path: &mut Vec<String>, expected: &Value, actual: &Value) -> Vec<String> {
    let at = |path: &[String]| format!("/{}", path.join("/"));
    if open(manifest, path) && expected.is_object() {
        let (Some(expected), Some(actual)) = (expected.as_object(), actual.as_object()) else {
            return vec![format!("{}: no longer an object", at(path))];
        };
        let mut found = Vec::new();
        for (key, value) in expected {
            path.push(key.clone());
            match actual.get(key) {
                Some(actual) => found.extend(drift(manifest, path, value, actual)),
                None => found.push(format!("{}: removed", at(path))),
            }
            path.pop();
        }
        return found;
    }
    if growing(manifest, path) {
        let kept = actual.as_array().map(Vec::as_slice).unwrap_or_default();
        let removed: Vec<_> = expected
            .as_array()
            .into_iter()
            .flatten()
            .filter(|value| !kept.contains(value))
            .collect();
        return removed
            .into_iter()
            .map(|value| format!("{}: {value} removed", at(path)))
            .collect();
    }
    if expected == actual {
        Vec::new()
    } else {
        vec![format!("{}: changed", at(path))]
    }
}

fn file_drift(file: &str, expected: &Value, mut actual: Value) -> Vec<String> {
    // Policy diagnostics added later do not replace the original gate fields.
    if let Some(fields) = actual.as_object_mut() {
        fields.remove("durability_policy");
        fields.remove("outcome_contract_version");
    }
    if let Some(d) = actual.get_mut("diagnostics").and_then(Value::as_object_mut) {
        d.remove("residency");
    }
    without_descriptions(&mut actual);
    let manifest = file == "measurement_manifest.json";
    drift(manifest, &mut Vec::new(), expected, &actual)
        .into_iter()
        .map(|problem| format!("{file}{problem}"))
        .collect()
}

fn frozen() -> Value {
    serde_json::from_str(include_str!("fixtures/gates-cycle25.json")).unwrap()
}

/// The Scratchpad checkout to compare with: `SCRATCHPAD_PROJECT_ROOT`, else
/// a sibling `../scratchpad`; none means there is nothing to compare.
fn project_root() -> Option<PathBuf> {
    std::env::var_os("SCRATCHPAD_PROJECT_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratchpad"))
                .filter(|path| path.join("benches").is_dir())
        })
}

#[test]
fn the_project_keeps_every_frozen_cycle25_gate() {
    let Some(root) = project_root() else {
        eprintln!("no Scratchpad checkout (SCRATCHPAD_PROJECT_ROOT): nothing to compare");
        return;
    };
    let mut problems = Vec::new();
    for (file, expected) in frozen().as_object().unwrap() {
        let path = root.join("benches").join(file);
        let actual: Value = serde_json::from_slice(&std::fs::read(&path).unwrap_or_else(|error| {
            panic!("{}: {error}; set SCRATCHPAD_PROJECT_ROOT", path.display())
        }))
        .unwrap();
        problems.extend(file_drift(file, expected, actual));
    }
    assert!(
        problems.is_empty(),
        "frozen gates removed or changed (needs a reviewed inventory revision, manifest version bump and rationale):\n{}",
        problems.join("\n")
    );
}

#[test]
fn additions_pass_and_removed_or_edited_frozen_gates_fail() {
    let frozen = frozen();
    let manifest = &frozen["measurement_manifest.json"];
    assert!(file_drift("measurement_manifest.json", manifest, manifest.clone()).is_empty());
    // New suites, groups, parameters, scenarios, budgets and selection marks are additions.
    let mut grown = manifest.clone();
    grown["suites"]["editor_frames"] = serde_json::json!({"editor_frame_typing": ["prose"]});
    grown["suites"]["promise_latency"]["tab_reorder_latency"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!(100_000));
    grown["probes"]["capacity_probe"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!("new_ceiling"));
    grown["capacity_budgets"]["new_ceiling"] = serde_json::json!({"threshold_ms": 1});
    grown["capacity_budgets"]["tab_count_ceiling"]["tags"] = serde_json::json!(["tabs"]);
    grown["capacity_budgets"]["tab_count_ceiling"]["control"] = serde_json::json!(true);
    assert_eq!(
        file_drift("measurement_manifest.json", manifest, grown.clone()),
        Vec::<String>::new()
    );
    // A removed parameter, a removed gate and an edited budget are drift.
    let mut shrunk = grown.clone();
    shrunk["suites"]["promise_latency"]["tab_reorder_latency"] = serde_json::json!([1000]);
    shrunk["capacity_budgets"]
        .as_object_mut()
        .unwrap()
        .remove("paste_size_ceiling");
    shrunk["capacity_budgets"]["tab_count_ceiling"]["threshold_ms"] = serde_json::json!(1e9);
    let problems = file_drift("measurement_manifest.json", manifest, shrunk);
    assert_eq!(problems.len(), 3, "{problems:?}");
    // In the metadata files every group entry is a gate: extra fields are edits.
    let targets = &frozen["benchmark_targets.json"];
    let mut edited = targets.clone();
    let group = edited.as_object_mut().unwrap().values_mut().next().unwrap();
    group["sample_size"] = serde_json::json!(50);
    assert_eq!(
        file_drift("benchmark_targets.json", targets, edited).len(),
        1
    );
}

#[test]
fn outcome_endpoints_and_policy_match_versioned_inventory() {
    let Some(root) = project_root() else {
        eprintln!("no Scratchpad checkout (SCRATCHPAD_PROJECT_ROOT): nothing to compare");
        return;
    };
    let manifest = scratchpad_performance_lens::outcomes::load(&root).unwrap();
    let snapshot = match manifest["durability_policy"]["version"].as_u64() {
        Some(1) => include_str!("fixtures/outcomes-v1.json"),
        Some(2) => include_str!("fixtures/outcomes-policy-v2.json"),
        version => panic!("unreviewed policy version: {version:?}"),
    };
    let expected: Value = serde_json::from_str(snapshot).unwrap();
    let mut actual = serde_json::json!({
        "outcome_contract_version":manifest["outcome_contract_version"],
        "durability_policy":manifest["durability_policy"],
        "residency_diagnostics":manifest["diagnostics"]["residency"]
    });
    for section in scratchpad_performance_lens::outcomes::SECTIONS {
        actual[section] = manifest[section]
            .as_object()
            .unwrap()
            .iter()
            .map(|(id, entry)| (id.clone(), entry["outcome"].clone()))
            .collect();
    }
    assert_eq!(
        actual, expected,
        "Outcome or policy drift requires a reviewed contract version and inventory revision"
    );
    assert!(
        !scratchpad_performance_lens::residency::analyze(&manifest, Vec::new(), &[])
            .unwrap()
            .complete
    );
}
