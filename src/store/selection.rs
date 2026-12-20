//! Which inventory cases a run selects, and why: today a run selects every
//! case its producers measure, narrowed by `--scenario` and, in a promise
//! run, to the scenarios the promises need.
use super::inventory::Inventory;
use super::record::Disposition;
use std::collections::BTreeSet;

/// What a producer measures, as the run store needs to know it.
#[derive(Clone, Debug)]
pub(crate) struct Producer {
    pub(crate) tool: &'static str,
    pub(crate) artifact: &'static str,
    pub(crate) benchmarks: &'static [&'static str],
    pub(crate) probes: &'static [&'static str],
    /// The only probe scenarios it runs, when it runs a subset.
    pub(crate) only: Option<BTreeSet<&'static str>>,
}

/// A producer as one run used it.
#[derive(Clone, Debug)]
pub(crate) struct Used {
    pub(crate) producer: Producer,
    /// It read an earlier Criterion run instead of running the suites.
    pub(crate) skip_bench: bool,
}

/// One disposition per inventory case, in inventory order.
pub(crate) fn dispositions(
    inventory: &Inventory,
    used: &[Used],
    scenarios: &[String],
) -> Vec<Disposition> {
    inventory
        .cases
        .iter()
        .map(|case| {
            let id = case.group.as_deref().unwrap_or_default();
            let Some(by) = used.iter().find(|used| measures(&used.producer, case)) else {
                return not_selected(&case.case_id, "no selected producer measures it", None);
            };
            let tool = by.producer.tool;
            let probe_case = matches!(case.kind, "capacity_budgets" | "resource_budgets");
            if probe_case && !scenarios.is_empty() && !scenarios.iter().any(|s| s == id) {
                return not_selected(&case.case_id, "not among --scenario", Some(tool));
            }
            if probe_case
                && by
                    .producer
                    .only
                    .as_ref()
                    .is_some_and(|only| !only.contains(id))
            {
                return not_selected(&case.case_id, "no promise needs it", Some(tool));
            }
            let reason = if case.kind == "criterion" && by.skip_bench {
                format!("{tool} reads an earlier Criterion run (--skip-bench)")
            } else {
                format!("measured by {tool}")
            };
            Disposition {
                case_id: case.case_id.clone(),
                selected: true,
                control: false,
                reason,
                producer: Some(tool.to_owned()),
            }
        })
        .collect()
}

/// The probe scenarios a promise run's `tool` runs: only those a promise
/// needs (`measure promises` runs the promise variants of capacity and
/// resources).
pub(crate) fn promise_scenarios(tool: &str) -> Option<BTreeSet<&'static str>> {
    match tool {
        "capacity" => Some(crate::producers::review::required_probe_scenarios(true)),
        "resources" => Some(crate::producers::review::required_probe_scenarios(false)),
        _ => None,
    }
}

fn not_selected(case_id: &str, reason: &str, producer: Option<&str>) -> Disposition {
    Disposition {
        case_id: case_id.to_owned(),
        selected: false,
        control: false,
        reason: reason.to_owned(),
        producer: producer.map(str::to_owned),
    }
}

pub(crate) fn measures(producer: &Producer, case: &super::inventory::CaseDef) -> bool {
    match case.kind {
        "criterion" => case
            .suite
            .as_deref()
            .is_some_and(|suite| producer.benchmarks.contains(&suite)),
        "probe_measurements" => producer.probes.contains(&case.tool.as_str()),
        "capacity_budgets" => producer.probes.contains(&"capacity_probe"),
        _ => producer.probes.contains(&"resource_probe"),
    }
}

#[cfg(test)]
mod tests {
    use super::{dispositions, Producer, Used};
    use crate::store::inventory::{CaseDef, Inventory};

    fn case(case_id: &str, kind: &'static str, tool: &str, suite: Option<&str>) -> CaseDef {
        CaseDef {
            case_id: case_id.into(),
            kind,
            tool: tool.into(),
            suite: suite.map(str::to_owned),
            group: case_id.split('/').nth(1).map(str::to_owned),
            parameter: None,
            budget: None,
            metric: None,
            unit: None,
            contract: None,
            policy: String::new(),
            definition: case_id.into(),
        }
    }

    #[test]
    fn producers_select_their_cases_and_scenarios_narrow_them() {
        let inventory = Inventory {
            origin: "read_at_run_start",
            manifest_sha256: None,
            metadata_sha256: None,
            registry: String::new(),
            cases: vec![
                case(
                    "capacity_budgets/a",
                    "capacity_budgets",
                    "capacity_probe",
                    None,
                ),
                case(
                    "capacity_budgets/b",
                    "capacity_budgets",
                    "capacity_probe",
                    None,
                ),
                case(
                    "criterion/g/1",
                    "criterion",
                    "criterion",
                    Some("frame_budget"),
                ),
                case(
                    "criterion/e/1",
                    "criterion",
                    "criterion",
                    Some("editor_frames"),
                ),
            ],
            promises: Vec::new(),
        };
        let capacity = Producer {
            tool: "capacity",
            artifact: "capacity_report.json",
            benchmarks: &[],
            probes: &["capacity_probe"],
            only: None,
        };
        let slowspots = Producer {
            tool: "slowspots",
            artifact: "slowspots.json",
            benchmarks: &["frame_budget"],
            probes: &[],
            only: None,
        };
        let used = [
            Used {
                producer: capacity,
                skip_bench: false,
            },
            Used {
                producer: slowspots,
                skip_bench: true,
            },
        ];
        let rows = dispositions(&inventory, &used, &["b".into()]);
        let summary: Vec<(bool, &str)> = rows
            .iter()
            .map(|row| (row.selected, row.reason.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                (false, "not among --scenario"),
                (true, "measured by capacity"),
                (
                    true,
                    "slowspots reads an earlier Criterion run (--skip-bench)"
                ),
                (false, "no selected producer measures it"),
            ]
        );
        let mut promise_only = used[0].clone();
        promise_only.producer.only = Some(["a"].into());
        let rows = dispositions(&inventory, &[promise_only], &[]);
        assert!(rows[0].selected);
        assert_eq!(rows[1].reason, "no promise needs it");
    }
}
