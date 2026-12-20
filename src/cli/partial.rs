//! A partial run's outcomes: what it ran and its verdicts, every gate it
//! did not run beside the latest full run's verdict, the comparison with
//! the accepted baseline, and the exit status it ends with.
use super::scope::Place;
use crate::artifacts::partial_outcomes::{
    LastFullVerdict, PartialComparison, PartialGate, PartialOutcomes, PartialPromise,
    PartialStatus, SCHEMA_VERSION,
};
use crate::artifacts::performance_review::{PerformanceReviewArtifact, PromiseHealth};
use crate::artifacts::selection_plan::RunKind;
use crate::store::Store;
use anyhow::Result;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use turso::Value as Sql;

/// How the run ended, as far as the outcomes need it.
pub(super) struct Ended<'a> {
    /// Producers that failed, and why.
    pub(super) failures: &'a [String],
    pub(super) source_changed: bool,
    /// The run store, for the latest full run's verdicts.
    pub(super) store: &'a Path,
}

/// A partial run's outcomes, written to its directory; `None` for a full run.
pub(super) fn outcomes(place: &Place, ended: &Ended<'_>) -> Option<PartialOutcomes> {
    if place.kind != RunKind::Partial {
        return None;
    }
    let scope = place.review_scope();
    let review = review(place);
    let store = Store::open_existing(ended.store).ok();
    let last_full = store
        .as_ref()
        .and_then(|store| last_full(store, place).ok())
        .unwrap_or_default();
    let gates = gates(place, review.as_ref().ok(), &last_full);
    let mut outcomes = PartialOutcomes {
        headline: headline(&gates),
        schema_version: SCHEMA_VERSION,
        run_scope: scope.as_ref().map(|s| s.scope.clone()).unwrap_or_default(),
        promises: promises(place, review.as_ref().ok()),
        gates,
        failing_gates: review
            .as_ref()
            .map(|review| review.summary.unique_failing_gates.clone())
            .unwrap_or_default(),
        comparison: comparison(review.as_ref().ok(), place),
        controls: controls(place, store.as_ref()),
        review_error: review.as_ref().err().map(|error| format!("{error:#}")),
        factor_failures: crate::highlight::of_directory(&place.directory, &place.root.project_root),
        control_drift: crate::quiet::drift(&place.directory, &crate::highlight::ARTIFACTS),
        status: PartialStatus::default(),
    };
    let noisy = review
        .as_ref()
        .map(|review| review.meta.noisy_sources.clone())
        .unwrap_or_default();
    outcomes.status = status(&outcomes, &noisy, ended);
    Some(outcomes)
}

/// The run's controls against their references; unchecked without a store.
fn controls(
    place: &Place,
    store: Option<&Store>,
) -> Vec<crate::artifacts::partial_outcomes::ControlCheck> {
    let cases: Vec<String> = place
        .selected
        .iter()
        .flat_map(|selected| &selected.resolution.dispositions)
        .filter(|d| d.control)
        .map(|d| d.case_id.clone())
        .collect();
    match store {
        Some(store) => super::controls::check(store, &place.run_id, &cases),
        None => cases
            .into_iter()
            .map(|case_id| crate::artifacts::partial_outcomes::ControlCheck {
                case_id,
                status: "unchecked".into(),
                detail: "no run store".into(),
            })
            .collect(),
    }
}

/// The review of the run's own directory, under its scope.
fn review(place: &Place) -> Result<PerformanceReviewArtifact> {
    let (inputs, context) = crate::producers::review::evaluate::read(&place.config)?;
    let scope = place.review_scope();
    let baseline = crate::baselines::default_path(&place.root);
    let annotate = |scenario: &mut _, evaluated: bool| {
        crate::baselines::annotate_at(
            &baseline,
            &context,
            std::slice::from_mut(scenario),
            evaluated,
        )
    };
    crate::producers::review::evaluate::evaluate(&inputs, scope.as_ref(), &annotate)
}

/// `n of m gates run; k not run`.
fn headline(gates: &[PartialGate]) -> String {
    let run = gates.iter().filter(|gate| gate.run).count();
    format!(
        "{run} of {} gates run; {} not run",
        gates.len(),
        gates.len() - run
    )
}

fn promises(place: &Place, review: Option<&PerformanceReviewArtifact>) -> Vec<PartialPromise> {
    let scope = place.scope();
    let evaluated = |id: &str| scope.evaluated_promises.iter().any(|p| p == id);
    crate::producers::review::dependencies::promise_ids()
        .into_iter()
        .map(|id| {
            let health = review
                .and_then(|review| review.scenarios.iter().find(|s| s.id == id))
                .map(|scenario| scenario.promise_health)
                .unwrap_or(if evaluated(id) {
                    PromiseHealth::Unmeasured
                } else {
                    PromiseHealth::NotEvaluated
                });
            PartialPromise {
                id: id.to_owned(),
                health,
            }
        })
        .collect()
}

fn gates(
    place: &Place,
    review: Option<&PerformanceReviewArtifact>,
    last_full: &BTreeMap<String, LastFullVerdict>,
) -> Vec<PartialGate> {
    let Some(selected) = &place.selected else {
        return Vec::new();
    };
    selected
        .plan
        .gates
        .iter()
        .map(|gate| PartialGate {
            id: gate.id.clone(),
            run: gate.run,
            verdict: if gate.run {
                review.map_or_else(|| "unmeasured".to_owned(), |r| verdict(r, &gate.id))
            } else {
                "not_run".to_owned()
            },
            last_full: last_full.get(&gate.id).cloned(),
        })
        .collect()
}

/// A run gate's verdict in the review: the outcome matrix's, or for a
/// Criterion gate, from its cases' budget statuses.
fn verdict(review: &PerformanceReviewArtifact, gate: &str) -> String {
    if let Some(row) = review
        .outcome_matrix
        .iter()
        .find(|row| format!("{}/{}", row.kind, row.id) == gate)
    {
        return row.verdict.clone();
    }
    let group = gate.strip_prefix("criterion/").unwrap_or(gate);
    let mut statuses = BTreeMap::new();
    for row in review.scenarios.iter().flat_map(|s| &s.evidence.latency) {
        if row["benchmark_key"] == group && row["evidence_kind"] != "frame" {
            let name = row["name"].as_str().unwrap_or_default().to_owned();
            statuses.insert(name, row["budget_status"].as_str().unwrap_or("").to_owned());
        }
    }
    combined(statuses.values().map(String::as_str))
}

/// One verdict for several cases' budget statuses.
fn combined<'a>(statuses: impl Iterator<Item = &'a str>) -> String {
    let statuses: Vec<&str> = statuses.collect();
    let verdict = if statuses.is_empty() {
        "unmeasured"
    } else if statuses.contains(&"fail") {
        "fail"
    } else if statuses.iter().all(|status| *status == "pass") {
        "pass"
    } else if statuses.contains(&"uncertain") {
        "uncertain"
    } else {
        "unmeasured"
    };
    verdict.to_owned()
}

fn comparison(review: Option<&PerformanceReviewArtifact>, place: &Place) -> PartialComparison {
    let baseline = crate::baselines::default_path(&place.root);
    let mut result = PartialComparison {
        reference: baseline.exists().then(|| baseline.display().to_string()),
        ..PartialComparison::default()
    };
    let mut regressed = BTreeSet::new();
    let mut not_compared = BTreeSet::new();
    for scenario in review.into_iter().flat_map(|review| &review.scenarios) {
        let compared = &scenario.baseline_comparison;
        result.compared_measurements += compared.compared_measurements;
        regressed.extend(compared.regressed_measurements.iter().cloned());
        not_compared.extend(compared.not_compared.iter().cloned());
    }
    result.regressed_measurements = regressed.into_iter().collect();
    result.gates_not_compared = not_compared.into_iter().collect();
    result
}

/// The exit status: 1 for a failed gate; 3 when the measurement cannot
/// decide (noise, a run gate unmeasured or uncertain, drifted controls,
/// sources changed, no review); else 1 for a regression or a failed
/// producer; else 0.
fn status(outcomes: &PartialOutcomes, noisy: &[String], ended: &Ended<'_>) -> PartialStatus {
    let mut reasons = Vec::new();
    let failed: BTreeSet<&str> = outcomes
        .failing_gates
        .iter()
        .map(String::as_str)
        .chain(
            outcomes
                .gates
                .iter()
                .filter(|gate| gate.run && gate.verdict == "fail")
                .map(|gate| gate.id.as_str()),
        )
        .collect();
    for gate in &failed {
        reasons.push(format!("{gate} failed"));
    }
    let unusable = unusable(outcomes, noisy, ended);
    reasons.extend(unusable.iter().cloned());
    for measurement in &outcomes.comparison.regressed_measurements {
        reasons.push(format!(
            "regressed against the accepted baseline: {measurement}"
        ));
    }
    reasons.extend(
        ended
            .failures
            .iter()
            .map(|failure| format!("producer failed: {failure}")),
    );
    let exit_code = if !failed.is_empty() {
        1
    } else if !unusable.is_empty() {
        3
    } else if !outcomes.comparison.regressed_measurements.is_empty() || !ended.failures.is_empty() {
        1
    } else {
        0
    };
    PartialStatus { exit_code, reasons }
}

/// Why the run's measurement cannot decide.
fn unusable(outcomes: &PartialOutcomes, noisy: &[String], ended: &Ended<'_>) -> Vec<String> {
    let mut reasons: Vec<String> = noisy
        .iter()
        .map(|source| format!("noisy measurement controls in {source}"))
        .collect();
    for gate in outcomes.gates.iter().filter(|gate| gate.run) {
        if matches!(gate.verdict.as_str(), "unmeasured" | "uncertain") {
            reasons.push(format!("{} is {}", gate.id, gate.verdict));
        }
    }
    for control in outcomes.controls.iter().filter(|c| c.status == "drifted") {
        reasons.push(format!(
            "control {} drifted: {}",
            control.case_id, control.detail
        ));
    }
    if ended.source_changed {
        reasons.push("the sources changed during the run".to_owned());
    }
    if let Some(error) = outcomes
        .review_error
        .as_ref()
        .filter(|_| outcomes.gates.iter().any(|gate| gate.run))
    {
        reasons.push(format!("the review could not be evaluated: {error}"));
    }
    reasons
}

/// The latest full run's verdict per gate, from the run store.
fn last_full(store: &Store, place: &Place) -> Result<BTreeMap<String, LastFullVerdict>> {
    let project = crate::store::project::identify(&place.root.project_root).project_id;
    let runs = store.rows(
        "SELECT r.run_id, datetime(r.started_at, 'unixepoch') FROM run r \
         WHERE r.project_id = ?1 AND r.run_id <> ?2 AND r.status <> 'running' \
         AND (r.kind = 'full' OR (r.kind IS NULL AND r.selection IN ('promises', 'all', 'all-with-flamegraphs') \
              AND r.arguments NOT LIKE '%--scenario%')) \
         AND EXISTS (SELECT 1 FROM gate_outcome g WHERE g.run_id = r.run_id) \
         ORDER BY r.started_at DESC LIMIT 1",
        vec![Sql::Text(project), Sql::Text(place.run_id.clone())],
    )?;
    let Some([Sql::Text(run_id), Sql::Text(started)]) = runs.first().map(Vec::as_slice) else {
        return Ok(BTreeMap::new());
    };
    let found = |verdict: String| LastFullVerdict {
        verdict,
        run_id: run_id.clone(),
        started: started.clone(),
    };
    let mut verdicts = BTreeMap::new();
    for row in store.rows(
        "SELECT kind || '/' || gate_id, verdict FROM gate_outcome WHERE run_id = ?1",
        vec![Sql::Text(run_id.clone())],
    )? {
        if let [Sql::Text(gate), Sql::Text(verdict)] = row.as_slice() {
            verdicts.insert(gate.clone(), found(verdict.clone()));
        }
    }
    let mut groups: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for row in store.rows(
        "SELECT inventory_case, budget_status FROM case_result WHERE run_id = ?1 AND inventory_case LIKE 'criterion/%'",
        vec![Sql::Text(run_id.clone())],
    )? {
        if let [Sql::Text(case), Sql::Text(status)] = row.as_slice() {
            let group = case.rsplit_once('/').map_or(case.as_str(), |(group, _)| group);
            groups
                .entry(group.to_owned())
                .or_default()
                .insert(case.clone(), status.clone());
        }
    }
    for (gate, statuses) in groups {
        verdicts
            .entry(gate)
            .or_insert_with(|| found(combined(statuses.values().map(String::as_str))));
    }
    Ok(verdicts)
}

/// Writes `partial-outcomes.json` and `.md` to the run's directory and
/// returns their bytes.
pub(super) fn write(
    directory: &Path,
    outcomes: &PartialOutcomes,
) -> Result<[(String, Vec<u8>); 2]> {
    let json = serde_json::to_vec_pretty(outcomes)?;
    let markdown =
        crate::highlight::placed(&markdown(outcomes), &outcomes.factor_failures).into_bytes();
    std::fs::write(directory.join("partial-outcomes.json"), &json)?;
    std::fs::write(directory.join("partial-outcomes.md"), &markdown)?;
    Ok([
        ("partial-outcomes.json".to_owned(), json),
        ("partial-outcomes.md".to_owned(), markdown),
    ])
}

fn markdown(outcomes: &PartialOutcomes) -> String {
    use std::fmt::Write;
    let mut text = format!(
        "# Partial outcomes: {}\n\nRun {} (`measure {}`, partial). This is not a full check: it says nothing about the gates it did not run, and no promise it did not evaluate passed or failed here.\n\n## Promises\n\n| Promise | Health |\n|---|---|\n",
        outcomes.headline, outcomes.run_scope.run_id, outcomes.run_scope.tool
    );
    for promise in &outcomes.promises {
        let health = serde_json::to_value(promise.health).unwrap_or(Value::Null);
        let _ = writeln!(
            text,
            "| {} | {} |",
            promise.id,
            health.as_str().unwrap_or("?")
        );
    }
    text.push_str("\n## Gates run\n\n| Gate | Verdict |\n|---|---|\n");
    for gate in outcomes.gates.iter().filter(|gate| gate.run) {
        let _ = writeln!(text, "| {} | {} |", gate.id, gate.verdict);
    }
    text.push_str(
        "\n## Gates not run\n\n| Gate | This run | Last full run's verdict | That run | Started |\n|---|---|---|---|---|\n",
    );
    for gate in outcomes.gates.iter().filter(|gate| !gate.run) {
        let (verdict, run, started) =
            gate.last_full
                .as_ref()
                .map_or(("no full run recorded", "", ""), |last| {
                    (
                        last.verdict.as_str(),
                        last.run_id.as_str(),
                        last.started.as_str(),
                    )
                });
        let _ = writeln!(
            text,
            "| {} | not_run | {verdict} | {run} | {started} |",
            gate.id
        );
    }
    let comparison = &outcomes.comparison;
    let _ = write!(
        text,
        "\n## Comparison\n\nReference: {}. Compared measurements: {}. Regressed: {}. Reference gates not compared: {}.\n",
        comparison.reference.as_deref().unwrap_or("none (no accepted baseline)"),
        comparison.compared_measurements,
        comparison.regressed_measurements.len(),
        comparison.gates_not_compared.len()
    );
    text.push_str("\n## Controls\n\n");
    if outcomes.controls.is_empty() {
        text.push_str("No control ran beside the selection.\n");
    }
    for control in &outcomes.controls {
        let _ = writeln!(
            text,
            "- {}: {} ({})",
            control.case_id, control.status, control.detail
        );
    }
    let _ = write!(text, "\n## Exit status {}\n\n", outcomes.status.exit_code);
    for reason in &outcomes.status.reasons {
        let _ = writeln!(text, "- {reason}");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::{headline, markdown, status, Ended};
    use crate::artifacts::partial_outcomes::{ControlCheck, PartialGate, PartialOutcomes};

    fn gate(id: &str, run: bool, verdict: &str) -> PartialGate {
        PartialGate {
            id: id.into(),
            run,
            verdict: verdict.into(),
            last_full: None,
        }
    }

    fn outcomes(verdicts: &[&str]) -> PartialOutcomes {
        let mut gates: Vec<PartialGate> = verdicts
            .iter()
            .enumerate()
            .map(|(index, verdict)| gate(&format!("g{index}"), true, verdict))
            .collect();
        gates.push(gate("other", false, "not_run"));
        PartialOutcomes {
            headline: headline(&gates),
            gates,
            ..PartialOutcomes::default()
        }
    }

    #[test]
    fn the_exit_status_never_lets_a_failure_or_an_unusable_measurement_pass() {
        let store = std::path::Path::new("/nonexistent");
        let quiet = Ended {
            failures: &[],
            source_changed: false,
            store,
        };
        let failed_producer = ["capacity: probe failed".to_owned()];
        let producer = Ended {
            failures: &failed_producer,
            ..quiet
        };
        let changed = Ended {
            source_changed: true,
            ..quiet
        };
        let regressed = |mut o: PartialOutcomes| {
            o.comparison.regressed_measurements = vec!["key".into()];
            o
        };
        let drifted = |mut o: PartialOutcomes| {
            o.controls = vec![ControlCheck {
                case_id: "c".into(),
                status: "drifted".into(),
                detail: "1.5x".into(),
            }];
            o
        };
        let noisy = ["resources".to_owned()];
        let cases: Vec<(&str, PartialOutcomes, &[String], &Ended<'_>, i32)> = vec![
            ("all pass", outcomes(&["pass", "pass"]), &[], &quiet, 0),
            (
                "failure and missing",
                outcomes(&["fail", "unmeasured"]),
                &[],
                &quiet,
                1,
            ),
            ("noisy pass", outcomes(&["pass"]), &noisy, &quiet, 3),
            ("noisy fail", outcomes(&["fail"]), &noisy, &quiet, 1),
            ("uncertain", outcomes(&["uncertain"]), &[], &quiet, 3),
            (
                "incomplete launch",
                outcomes(&["unmeasured"]),
                &[],
                &producer,
                3,
            ),
            (
                "regression despite passing",
                regressed(outcomes(&["pass"])),
                &[],
                &quiet,
                1,
            ),
            (
                "regression, controls drifted",
                drifted(regressed(outcomes(&["pass"]))),
                &[],
                &quiet,
                3,
            ),
            ("producer failed", outcomes(&["pass"]), &[], &producer, 1),
            ("sources changed", outcomes(&["pass"]), &[], &changed, 3),
        ];
        for (name, mut outcomes, noisy, ended, code) in cases {
            outcomes.status = status(&outcomes, noisy, ended);
            assert_eq!(
                outcomes.status.exit_code, code,
                "{name}: {:?}",
                outcomes.status.reasons
            );
            if code != 0 {
                assert!(!outcomes.status.reasons.is_empty(), "{name}");
            }
        }
    }

    #[test]
    fn the_outcomes_start_with_the_count_and_list_every_gate_not_run() {
        let outcomes = outcomes(&["pass"]);
        assert_eq!(outcomes.headline, "1 of 2 gates run; 1 not run");
        let text = markdown(&outcomes);
        assert!(text.starts_with("# Partial outcomes: 1 of 2 gates run; 1 not run\n"));
        assert!(text.contains("| other | not_run | no full run recorded |  |  |"));
        let json = serde_json::to_string_pretty(&outcomes).unwrap();
        assert!(json.lines().nth(1).unwrap().contains("\"headline\""));
    }
}
