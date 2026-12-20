//! An A/B run's samples as the comparison reads them: every used block
//! attempt from the store, as ABBA rounds per case (the same whether the
//! attempt ran in this run or was carried from an interrupted one), and
//! which cases are still undecided.
use super::history;
use super::stats::{self, Half, Round};
use crate::frames::DevCase;
use crate::store::{as_number, as_text, Store};
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
use turso::Value as Sql;

/// The cases still undecided after the rounds so far.
pub(super) fn undecided(
    rounds: &BTreeMap<String, Vec<Round>>,
    thresholds: &BTreeMap<String, history::Threshold>,
    seed: u64,
) -> BTreeSet<DevCase> {
    rounds
        .iter()
        .filter_map(|(case_id, rounds)| {
            let case = dev_case(case_id)?;
            let threshold = thresholds.get(case_id)?.value;
            let comparison = stats::compare(rounds, stats::case_seed(seed, case_id))?;
            let verdict = stats::verdict(comparison.lower, comparison.upper, threshold);
            (verdict == stats::Verdict::Undecided).then_some(case)
        })
        .collect()
}

/// `development/SUITE/GROUP/PARAMETER` back to its case.
pub(super) fn dev_case(case_id: &str) -> Option<DevCase> {
    let rest = case_id.strip_prefix("development/")?;
    let (suite, id) = rest.split_once('/')?;
    Some(DevCase::new(suite, id))
}

/// Every used attempt's samples, as rounds per case, from the store (the
/// same whether an attempt ran in this run or was carried).
pub(super) fn rounds_by_case(store: &Store, run_id: &str) -> Result<BTreeMap<String, Vec<Round>>> {
    let rows = store.rows(
        "SELECT b.block, b.round, b.attempt, b.schedule, l.half, l.side, r.case_id, r.iterations, r.times_ns \
         FROM ab_block b JOIN frame_launch l ON l.run_id = b.run_id AND l.block = b.block AND l.round = b.round \
         AND l.attempt = b.attempt JOIN frame_result r ON r.run_id = l.run_id AND r.launch = l.ordinal \
         WHERE b.run_id = ?1 AND b.used = 1 ORDER BY b.block, b.round, b.attempt, l.position",
        vec![Sql::Text(run_id.to_owned())],
    )?;
    type Key = (String, i64, i64, i64);
    let mut halves: BTreeMap<Key, [Half; 2]> = BTreeMap::new();
    for row in &rows {
        let number = |index: usize| as_number(&row[index]).unwrap_or(-1.0) as i64;
        let (Some(case), Some(schedule), Some(side)) =
            (as_text(&row[6]), as_text(&row[3]), as_text(&row[5]))
        else {
            continue;
        };
        let half = usize::from(number(4) == 1);
        let abba = schedule == "ABBA";
        let entry = halves
            .entry((case, number(0), number(1), number(2)))
            .or_insert_with(|| empty_round(abba));
        let samples = per_iteration(row.get(7), row.get(8));
        if side == "base" {
            entry[half].base = samples;
        } else {
            entry[half].candidate = samples;
        }
    }
    let mut rounds: BTreeMap<String, Vec<Round>> = BTreeMap::new();
    for ((case, ..), round) in halves {
        rounds.entry(case).or_default().push(round);
    }
    Ok(rounds)
}

fn empty_round(abba: bool) -> Round {
    let half = |base_first| Half {
        base_first,
        base: Vec::new(),
        candidate: Vec::new(),
    };
    [half(abba), half(!abba)]
}

fn per_iteration(iterations: Option<&Sql>, times: Option<&Sql>) -> Vec<f64> {
    let parse = |value: Option<&Sql>| -> Vec<f64> {
        value
            .and_then(as_text)
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    };
    let (iterations, times) = (parse(iterations), parse(times));
    iterations.iter().zip(&times).map(|(n, t)| t / n).collect()
}
