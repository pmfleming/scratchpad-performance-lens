//! What earlier runs on this machine tell an A/B run: each case's
//! A-against-A history (which sets its threshold and the launch-pair noise
//! its interval pools) and how long a case takes (which sizes the blocks
//! and the expected minutes).
use super::stats::{self, Prior};
use crate::frames::DevCase;
use crate::store::{as_number, as_text, Store};
use anyhow::Result;
use serde_json::Value;
use std::collections::BTreeMap;
use turso::Value as Sql;

/// The smallest threshold: a change under 1% is never called a change.
pub(crate) const FLOOR: f64 = 0.01;
/// The threshold of a case with no A-against-A history on this machine.
pub(crate) const DEFAULT: f64 = 0.02;

/// A case's threshold (a fraction of the base), where it came from, and
/// the launch-pair noise its A-against-A history shows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Threshold {
    pub(crate) value: f64,
    pub(crate) source: String,
    pub(crate) prior: Option<Prior>,
}

/// A case's A-against-A history: the largest deviation of its ratio from 1
/// (a fraction), the pooled pair noise, and how many runs.
#[derive(Clone, Debug, Default)]
struct History {
    spread: f64,
    prior: Prior,
    runs: usize,
}

impl History {
    /// Adds one A-against-A run's launch-pair log ratios of the case.
    fn add(&mut self, pairs: &[f64]) {
        if pairs.is_empty() {
            return;
        }
        let ratio = pairs.iter().sum::<f64>() / pairs.len() as f64;
        self.spread = self.spread.max(ratio.abs().exp() - 1.0);
        self.runs += 1;
        self.prior.squares += stats::squares(pairs);
        self.prior.degrees += pairs.len() - 1;
    }
}

/// Each case's threshold: the larger of 1% and the largest deviation from 1
/// of its ratio in any finished A-against-A run on this machine computed
/// the same way, else 2%; and the pair noise those runs show.
pub(crate) fn thresholds(
    store: &Store,
    machine_identity: &str,
    cases: &[DevCase],
) -> Result<BTreeMap<String, Threshold>> {
    let histories = histories(store, machine_identity)?;
    Ok(cases
        .iter()
        .map(|case| {
            let threshold = match histories.get(&case.case_id()) {
                Some(history) => Threshold {
                    value: history.spread.max(FLOOR),
                    source: format!(
                        "A-against-A spread {:.2}% over {} run(s) on this machine (floor 1%)",
                        history.spread * 100.0,
                        history.runs
                    ),
                    prior: Some(history.prior),
                },
                None => Threshold {
                    value: DEFAULT,
                    source: "no A-against-A history on this machine: 2%".into(),
                    prior: None,
                },
            };
            (case.case_id(), threshold)
        })
        .collect())
}

/// The A-against-A history per case, from the launches of every finished
/// A/B run on this machine computed the same way whose two sides used one
/// executable for the case's suite.
fn histories(store: &Store, machine_identity: &str) -> Result<BTreeMap<String, History>> {
    // A fast screen's pairs are not A-against-A history.
    let not_fast = if store.has_table("fast_run") {
        "AND NOT EXISTS (SELECT 1 FROM fast_run x WHERE x.run_id = f.run_id) "
    } else {
        ""
    };
    let runs = store.rows(
        &format!(
            "SELECT f.run_id, f.sides FROM frame_run f JOIN run r ON r.run_id = f.run_id \
             WHERE f.purpose = 'ab' AND f.machine_identity = ?1 AND f.statistic = ?2 \
             AND r.status = 'completed' {not_fast}ORDER BY r.started_at"
        ),
        vec![
            Sql::Text(machine_identity.to_owned()),
            Sql::Text(stats::METHOD.to_owned()),
        ],
    )?;
    let mut histories: BTreeMap<String, History> = BTreeMap::new();
    for row in runs {
        let (Some(run), Some(sides)) = (as_text(&row[0]), as_text(&row[1])) else {
            continue;
        };
        for (case_id, rounds) in super::samples::rounds_by_case(store, &run)? {
            let same = super::samples::dev_case(&case_id)
                .is_some_and(|case| same_executable(&sides, &case.suite));
            if same {
                histories
                    .entry(case_id)
                    .or_default()
                    .add(&stats::pairs(&rounds));
            }
        }
    }
    Ok(histories)
}

/// Whether both sides of a run used the same executable for `suite`.
pub(crate) fn same_executable(sides: &str, suite: &str) -> bool {
    let Ok(sides) = serde_json::from_str::<Value>(sides) else {
        return false;
    };
    let base = &sides["base"]["executables"][suite];
    base.is_string() && *base == sides["candidate"]["executables"][suite]
}

/// Seconds per case and launch that earlier launches of `sha256` took
/// with the same window arguments; `None` without history.
pub(crate) fn case_seconds(store: &Store, sha256: &str, windows: &[String]) -> Option<f64> {
    let rows = store
        .rows(
            "SELECT l.seconds, l.arguments, COUNT(r.case_id) FROM frame_launch l \
             JOIN frame_result r ON r.run_id = l.run_id AND r.launch = l.ordinal \
             WHERE l.executable_sha256 = ?1 AND l.carried_from IS NULL GROUP BY l.run_id, l.ordinal",
            vec![Sql::Text(sha256.to_owned())],
        )
        .ok()?;
    let per_case: Vec<f64> = rows
        .iter()
        .filter(|row| as_text(&row[1]).is_some_and(|args| same_windows(&args, windows)))
        .filter_map(|row| Some(as_number(&row[0])? / as_number(&row[2])?.max(1.0)))
        .collect();
    (!per_case.is_empty()).then(|| crate::frames::results::median(&per_case))
}

fn same_windows(arguments: &str, windows: &[String]) -> bool {
    let Ok(arguments) = serde_json::from_str::<Vec<String>>(arguments) else {
        return false;
    };
    let given = |name: &str| {
        arguments
            .iter()
            .position(|a| a == name)
            .and_then(|at| arguments.get(at + 1))
    };
    let wanted = |name: &str| {
        windows
            .iter()
            .position(|a| a == name)
            .and_then(|at| windows.get(at + 1))
    };
    given("--warm-up-time") == wanted("--warm-up-time")
        && given("--measurement-time") == wanted("--measurement-time")
}

#[cfg(test)]
mod tests {
    use super::{same_executable, same_windows};

    #[test]
    fn a_against_a_means_one_executable_on_both_sides_of_the_suite() {
        let sides = r#"{"base":{"executables":{"editor_frames":"aa","frame_budget":"bb"}},
            "candidate":{"executables":{"editor_frames":"aa","frame_budget":"cc"}}}"#;
        assert!(same_executable(sides, "editor_frames"));
        assert!(!same_executable(sides, "frame_budget"));
        assert!(!same_executable(sides, "search_speed"));
        let given = |w: &str, m: &str| {
            vec![
                "--warm-up-time".to_owned(),
                w.to_owned(),
                "--measurement-time".to_owned(),
                m.to_owned(),
            ]
        };
        assert!(same_windows(
            r#"["--bench","--noplot","--warm-up-time","1","--measurement-time","2","^x$"]"#,
            &given("1", "2")
        ));
        assert!(!same_windows(r#"["--bench","--noplot"]"#, &given("1", "2")));
        assert!(same_windows(r#"["--bench","--noplot"]"#, &[]));
    }
}
