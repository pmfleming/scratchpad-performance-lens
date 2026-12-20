//! What the project declares for selection: `tags` and `control` marks on
//! its cases. None of them is part of a case's definition (two runs of a
//! case compare whatever tags it carries), and a project that declares none
//! works as before.
//!
//! - In `benches/measurement_manifest.json`, an entry of `capacity_budgets`,
//!   `resource_budgets` or `probe_measurements` may carry `"tags": [..]`
//!   and `"control": true`.
//! - In `benches/benchmark_targets.json` and
//!   `benches/search_benchmark_targets.json`, a Criterion group may carry
//!   `"tags": [..]` (every parameter of the group) and
//!   `"control_parameters": [..]` (those parameters are controls).
//! - A Criterion group whose metadata the project does not own (it uses the
//!   lens's built-in fallback, which a project entry would replace) is marked
//!   in the manifest's top-level `criterion_marks`, by group, with the same
//!   two fields.
use crate::store::inventory::Inventory;
use anyhow::{bail, ensure, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The manifest section that marks Criterion groups whose metadata the project
/// does not own (the lens's built-in fallback): `{"GROUP": {"tags": [..],
/// "control_parameters": [..]}}`.
pub(crate) const CRITERION_MARKS: &str = "criterion_marks";

/// The manifest's Criterion marks by group.
fn criterion_marks(manifest: &Value) -> HashMap<String, Value> {
    manifest[CRITERION_MARKS]
        .as_object()
        .map(|groups| groups.clone().into_iter().collect())
        .unwrap_or_default()
}

/// The fields that mark a case for selection and never define it.
pub(crate) const FIELDS: [&str; 3] = ["tags", "control", "control_parameters"];

/// The project's marks, by inventory case id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Marks {
    pub(crate) tags: BTreeMap<String, BTreeSet<String>>,
    pub(crate) controls: BTreeSet<String>,
}

impl Marks {
    /// Reads the marks of every inventory case, refusing malformed ones and
    /// controls that name no case.
    pub(crate) fn read(
        inventory: &Inventory,
        manifest: &Value,
        metadata: &HashMap<String, Value>,
    ) -> Result<Self> {
        let mut marks = Self::default();
        for case in &inventory.cases {
            let group = case.group.as_deref().unwrap_or_default();
            let entries = match case.kind {
                "criterion" => [
                    metadata.get(group).unwrap_or(&Value::Null),
                    &manifest[CRITERION_MARKS][group],
                ],
                kind => [&manifest[kind][group], &Value::Null],
            };
            for entry in entries {
                marks.add(entry, case)?;
            }
        }
        marks.check_control_parameters(inventory, metadata)?;
        marks.check_control_parameters(inventory, &criterion_marks(manifest))?;
        Ok(marks)
    }

    /// The marks `entry` puts on `case`.
    fn add(&mut self, entry: &Value, case: &crate::store::inventory::CaseDef) -> Result<()> {
        let tags = tag_list(entry, &case.case_id)?;
        if !tags.is_empty() {
            self.tags
                .entry(case.case_id.clone())
                .or_default()
                .extend(tags);
        }
        if is_control(entry, case.kind, case.parameter.as_deref(), &case.case_id)? {
            self.controls.insert(case.case_id.clone());
        }
        Ok(())
    }

    /// Every case carrying `tag`.
    pub(crate) fn tagged(&self, tag: &str) -> BTreeSet<String> {
        self.tags
            .iter()
            .filter(|(_, tags)| tags.contains(tag))
            .map(|(case, _)| case.clone())
            .collect()
    }

    /// A control parameter that names no declared parameter of its group is
    /// a manifest error, not a silent no-op.
    fn check_control_parameters(
        &self,
        inventory: &Inventory,
        metadata: &HashMap<String, Value>,
    ) -> Result<()> {
        for (group, meta) in metadata {
            for parameter in meta["control_parameters"].as_array().into_iter().flatten() {
                let id = format!("criterion/{group}/{}", parameter_text(parameter));
                ensure!(
                    inventory.cases.iter().any(|case| case.case_id == id),
                    "{group}: control parameter {parameter} is not a declared parameter of the group"
                );
            }
        }
        Ok(())
    }
}

fn tag_list(entry: &Value, case_id: &str) -> Result<BTreeSet<String>> {
    let Some(tags) = entry.get("tags") else {
        return Ok(BTreeSet::new());
    };
    let Some(tags) = tags.as_array() else {
        bail!("{case_id}: tags must be a list of names");
    };
    tags.iter()
        .map(|tag| match tag.as_str().map(str::trim) {
            Some(name) if !name.is_empty() && !name.contains(char::is_whitespace) => {
                Ok(name.to_owned())
            }
            _ => bail!("{case_id}: tag {tag} must be a nonempty name without spaces"),
        })
        .collect()
}

fn is_control(entry: &Value, kind: &str, parameter: Option<&str>, case_id: &str) -> Result<bool> {
    if kind == "criterion" {
        let Some(parameters) = entry.get("control_parameters") else {
            return Ok(false);
        };
        let Some(parameters) = parameters.as_array() else {
            bail!("{case_id}: control_parameters must be a list");
        };
        return Ok(parameters
            .iter()
            .any(|value| Some(parameter_text(value).as_str()) == parameter));
    }
    match entry.get("control") {
        None => Ok(false),
        Some(Value::Bool(control)) => Ok(*control),
        Some(other) => bail!("{case_id}: control must be true or false, not {other}"),
    }
}

/// A parameter as the inventory spells it.
fn parameter_text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

/// An entry without its selection marks: what a case's definition hashes.
pub(crate) fn without(entry: &Value) -> Value {
    let mut entry = entry.clone();
    if let Some(fields) = entry.as_object_mut() {
        for field in FIELDS {
            fields.remove(field);
        }
    }
    entry
}

#[cfg(test)]
mod tests {
    use super::Marks;
    use crate::store::inventory::read;
    use serde_json::json;

    fn inventory(
        manifest: serde_json::Value,
        targets: serde_json::Value,
    ) -> (crate::store::inventory::Inventory, serde_json::Value) {
        let files = move |path: &str| match path {
            "benches/measurement_manifest.json" => Some(manifest.to_string().into_bytes()),
            "benches/benchmark_targets.json" => Some(targets.to_string().into_bytes()),
            _ => None,
        };
        let inventory = read("read_at_run_start", &files).unwrap();
        let manifest = serde_json::from_slice(&files("benches/measurement_manifest.json").unwrap());
        (inventory, manifest.unwrap())
    }

    #[test]
    fn tags_and_controls_come_from_entries_and_groups_and_do_not_define_cases() {
        let manifest = json!({
            "suites": {"promise_latency": {"tab_reorder_latency": [1000, 10000]}},
            "capacity_budgets": {"tab_count_ceiling": {"threshold_ms": 16, "tags": ["tabs", "capacity"], "control": true}},
        });
        let targets = json!({"tab_reorder_latency": {"threshold_ms": 5, "tags": ["tabs"], "control_parameters": [1000]}});
        let (marked, manifest_value) = inventory(manifest.clone(), targets.clone());
        let metadata = crate::shared::benchmark_metadata_from(&|path| {
            (path == "benches/benchmark_targets.json").then(|| targets.to_string())
        });
        let marks = Marks::read(&marked, &manifest_value, &metadata).unwrap();
        assert_eq!(
            marks.tagged("tabs").into_iter().collect::<Vec<_>>(),
            [
                "capacity_budgets/tab_count_ceiling",
                "criterion/tab_reorder_latency/1000",
                "criterion/tab_reorder_latency/10000"
            ]
        );
        assert_eq!(
            marks.controls.iter().collect::<Vec<_>>(),
            [
                "capacity_budgets/tab_count_ceiling",
                "criterion/tab_reorder_latency/1000"
            ]
        );
        // The same cases without marks have the same definitions.
        let mut plain_manifest = manifest;
        plain_manifest["capacity_budgets"]["tab_count_ceiling"] = json!({"threshold_ms": 16});
        let (plain, _) = inventory(
            plain_manifest,
            json!({"tab_reorder_latency": {"threshold_ms": 5}}),
        );
        let ids = |inventory: &crate::store::inventory::Inventory| {
            inventory
                .cases
                .iter()
                .map(|case| case.id())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&marked), ids(&plain));
    }

    #[test]
    fn malformed_marks_are_refused() {
        for (entry, targets) in [
            (json!({"tags": "tabs"}), json!({})),
            (json!({"tags": ["two words"]}), json!({})),
            (json!({"control": "yes"}), json!({})),
            (
                json!({}),
                json!({"tab_reorder_latency": {"control_parameters": [5]}}),
            ),
        ] {
            let manifest = json!({
                "suites": {"promise_latency": {"tab_reorder_latency": [1000]}},
                "capacity_budgets": {"tab_count_ceiling": entry},
            });
            let (inventory, manifest) = inventory(manifest, targets.clone());
            let metadata = crate::shared::benchmark_metadata_from(&|path| {
                (path == "benches/benchmark_targets.json").then(|| targets.to_string())
            });
            assert!(Marks::read(&inventory, &manifest, &metadata).is_err());
        }
    }
}

#[cfg(test)]
mod manifest_marks {
    use super::Marks;
    use serde_json::json;

    #[test]
    fn groups_without_project_metadata_are_marked_in_the_manifest() {
        let manifest = json!({
            "suites": {"frame_budget": {"ui_render_frame_120hz": ["steady_workspace"]}},
            "criterion_marks": {"ui_render_frame_120hz": {"tags": ["frames"], "control_parameters": ["steady_workspace"]}},
        });
        let text = manifest.to_string();
        let files = |path: &str| {
            (path == "benches/measurement_manifest.json").then(|| text.clone().into_bytes())
        };
        let inventory = crate::store::inventory::read("read_at_run_start", &files).unwrap();
        let metadata = crate::shared::benchmark_metadata_from(&|_| None);
        let marks = Marks::read(&inventory, &manifest, &metadata).unwrap();
        let case = "criterion/ui_render_frame_120hz/steady_workspace";
        assert!(marks.tagged("frames").contains(case));
        assert!(marks.controls.contains(case));
        let mut wrong = manifest;
        wrong["criterion_marks"]["ui_render_frame_120hz"]["control_parameters"] = json!(["other"]);
        assert!(Marks::read(&inventory, &wrong, &metadata).is_err());
    }
}
