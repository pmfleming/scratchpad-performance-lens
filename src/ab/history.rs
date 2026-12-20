//! What earlier runs on this machine tell an A/B run: each case's
//! A-against-A spread (which sets its threshold) and how long a case takes
//! (which sizes the blocks and the expected minutes).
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

/// A case's threshold (a fraction of the base) and where it came from.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Threshold {
    pub(crate) value: f64,
    pub(crate) source: String,
}

/// Each case's threshold: the larger of 1% and its A-against-A spread on
/// this machine (the widest interval bound any finished A-against-A run
/// gave it, as a fraction), else 2%.
pub(crate) fn thresholds(
    store: &Store,
    machine_identity: &str,
    cases: &[DevCase],
) -> Result<BTreeMap<String, Threshold>> {
    let spreads = spreads(store, machine_identity)?;
    Ok(cases
        .iter()
        .map(|case| {
            let threshold = match spreads.get(&case.case_id()) {
                Some((spread, runs)) => Threshold {
                    value: spread.max(FLOOR),
                    source: format!(
                        "A-against-A spread {:.2}% over {runs} run(s) on this machine (floor 1%)",
                        spread * 100.0
                    ),
                },
                None => Threshold {
                    value: DEFAULT,
                    source: "no A-against-A history on this machine: 2%".into(),
                },
            };
            (case.case_id(), threshold)
        })
        .collect())
}

/// The A-against-A spread per case and how many runs gave it.
fn spreads(store: &Store, machine_identity: &str) -> Result<BTreeMap<String, (f64, usize)>> {
    let rows = store.rows(
        "SELECT v.case_id, v.suite, v.lower, v.upper, f.sides FROM ab_verdict v \
         JOIN frame_run f ON f.run_id = v.run_id JOIN run r ON r.run_id = v.run_id \
         WHERE f.machine_identity = ?1 AND r.status = 'completed' AND v.lower IS NOT NULL",
        vec![Sql::Text(machine_identity.to_owned())],
    )?;
    let mut spreads: BTreeMap<String, (f64, usize)> = BTreeMap::new();
    for row in rows {
        let (Some(case), Some(suite), Some(lower), Some(upper), Some(sides)) = (
            as_text(&row[0]),
            as_text(&row[1]),
            as_number(&row[2]),
            as_number(&row[3]),
            as_text(&row[4]),
        ) else {
            continue;
        };
        if !same_executable(&sides, &suite) {
            continue;
        }
        let spread = lower.ln().abs().max(upper.ln().abs()).exp() - 1.0;
        let entry = spreads.entry(case).or_insert((0.0, 0));
        *entry = (entry.0.max(spread), entry.1 + 1);
    }
    Ok(spreads)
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
