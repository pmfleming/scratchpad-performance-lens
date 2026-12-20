//! `splens ab --resume RUN`: a new run that carries the complete blocks of
//! an interrupted one and runs the rest.
//!
//! A block's launches and its `ab_block` row are committed in one
//! transaction when the block ends, so a block in the store is complete; a
//! block cut short left nothing and runs again whole. Blocks are carried
//! only when both sides' executables (by SHA-256), the windows and the
//! machine identity are those of the new run, and the block holds the same
//! cases; otherwise nothing is carried and the run says why. Carried rows
//! keep the boot they ran in, so a comparison that spans a restart says so.
use crate::selection::usage;
use crate::store::{as_number, as_text, Store};
use anyhow::Result;
use serde_json::Value;
use std::collections::BTreeMap;
use turso::Value as Sql;

/// What the new run must equal for blocks to be carried.
pub(crate) struct Identity<'a> {
    pub(crate) sides: &'a Value,
    pub(crate) windows: &'a Value,
    pub(crate) machine: &'a str,
}

/// One committed attempt of the interrupted run.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OldAttempt {
    pub(crate) attempt: i64,
    pub(crate) cases: String,
    pub(crate) boot_id: Option<String>,
    pub(crate) noisy: bool,
}

/// What a resumed run may carry.
#[derive(Clone, Debug, Default)]
pub(crate) struct Carry {
    pub(crate) from: String,
    /// Why nothing is carried, when nothing is.
    pub(crate) refused: Option<String>,
    attempts: BTreeMap<(i64, i64), Vec<OldAttempt>>,
}

/// The interrupted run's seed, to draw the same block orders.
pub(crate) fn seed(store: &Store, run: &str) -> Option<u64> {
    let rows = store
        .rows(
            "SELECT seed FROM frame_run WHERE run_id = ?1",
            vec![Sql::Text(run.to_owned())],
        )
        .ok()?;
    rows.first()
        .and_then(|row| as_number(&row[0]))
        .map(|seed| seed as u64)
}

/// The interrupted run's blocks, to plan the same ones.
pub(crate) fn blocks(store: &Store, run: &str) -> Option<Vec<super::schedule::Block>> {
    let rows = store
        .rows(
            "SELECT blocks FROM frame_run WHERE run_id = ?1",
            vec![Sql::Text(run.to_owned())],
        )
        .ok()?;
    let recorded: Vec<Value> = serde_json::from_str(&as_text(rows.first()?.first()?)?).ok()?;
    recorded
        .iter()
        .enumerate()
        .map(|(index, block)| {
            let suite = block["suite"].as_str()?;
            let cases = block["cases"]
                .as_array()?
                .iter()
                .map(|id| Some(crate::frames::DevCase::new(suite, id.as_str()?)))
                .collect::<Option<Vec<_>>>()?;
            Some(super::schedule::Block {
                index,
                suite: suite.to_owned(),
                cases,
            })
        })
        .collect()
}

/// Reads what `run` lets the new run carry.
pub(crate) fn load(store: &Store, run: &str, now: &Identity<'_>) -> Result<Carry> {
    let rows = store.rows(
        "SELECT f.purpose, f.sides, f.windows, f.machine_identity, r.status FROM frame_run f \
         JOIN run r ON r.run_id = f.run_id WHERE f.run_id = ?1",
        vec![Sql::Text(run.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        return Err(usage(format!(
            "--resume {run}: no such A/B run in the store"
        )));
    };
    let text = |index: usize| as_text(&row[index]).unwrap_or_default();
    if text(0) != "ab" {
        return Err(usage(format!("--resume {run}: not an A/B run")));
    }
    if text(4) == "running" {
        return Err(usage(format!(
            "--resume {run}: that run is still running (its process is alive)"
        )));
    }
    let fast = store.has_table("fast_run")
        && store.integer(
            "SELECT COUNT(*) FROM fast_run WHERE run_id = ?1",
            vec![Sql::Text(run.to_owned())],
        )? > 0;
    if fast {
        return Err(usage(format!(
            "--resume {run}: a fast screen is not resumed; run it again"
        )));
    }
    let mut carry = Carry {
        from: run.to_owned(),
        ..Carry::default()
    };
    carry.refused = refusal(&text(1), &text(2), &text(3), now);
    if carry.refused.is_none() {
        carry.attempts = attempts(store, run)?;
    }
    Ok(carry)
}

/// Why blocks of a run with these `sides`, `windows` and `machine` cannot
/// be carried into the new one.
fn refusal(sides: &str, windows: &str, machine: &str, now: &Identity<'_>) -> Option<String> {
    let parse = |text: &str| serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
    let sides = parse(sides);
    for side in ["base", "candidate"] {
        if sides[side]["executables"] != now.sides[side]["executables"] {
            return Some(format!("the {side} executables differ (SHA-256)"));
        }
    }
    if parse(windows) != *now.windows {
        return Some("the windows differ".into());
    }
    (machine != now.machine).then(|| "the machine identity differs".into())
}

fn attempts(store: &Store, run: &str) -> Result<BTreeMap<(i64, i64), Vec<OldAttempt>>> {
    let rows = store.rows(
        "SELECT block, round, attempt, cases, boot_id, control_status FROM ab_block \
         WHERE run_id = ?1 ORDER BY block, round, attempt",
        vec![Sql::Text(run.to_owned())],
    )?;
    let mut attempts: BTreeMap<(i64, i64), Vec<OldAttempt>> = BTreeMap::new();
    for row in rows {
        let number = |index: usize| as_number(&row[index]).unwrap_or(-1.0) as i64;
        attempts
            .entry((number(0), number(1)))
            .or_default()
            .push(OldAttempt {
                attempt: number(2),
                cases: as_text(&row[3]).unwrap_or_default(),
                boot_id: as_text(&row[4]),
                noisy: as_text(&row[5]).as_deref() == Some("noisy"),
            });
    }
    Ok(attempts)
}

impl Carry {
    /// The attempts of `block` in `round` holding exactly `cases` (their
    /// ids as JSON); empty when there are none to carry.
    pub(crate) fn attempts(&self, block: i64, round: i64, cases: &str) -> Vec<OldAttempt> {
        self.attempts
            .get(&(block, round))
            .into_iter()
            .flatten()
            .filter(|attempt| attempt.cases == cases)
            .cloned()
            .collect()
    }
}

/// Copies a launch of run ?3 (ordinal ?4) into run ?1 as launch ?2.
const COPY_LAUNCH: &str = "INSERT INTO frame_launch(run_id, ordinal, block, round, attempt, half, position, side, suite, \
             executable_sha256, arguments, started_at, seconds, exit_code, timed_out, windows_honoured, carried_from) \
             SELECT ?1, ?2, block, round, attempt, half, position, side, suite, executable_sha256, arguments, \
             started_at, seconds, exit_code, timed_out, windows_honoured, COALESCE(carried_from, ?3) \
             FROM frame_launch WHERE run_id = ?3 AND ordinal = ?4";

/// Copies the results of launch ?4 of run ?3 into run ?1 as launch ?2.
const COPY_RESULTS: &str = "INSERT INTO frame_result(run_id, launch, case_id, executable_sha256, suite, criterion_id, sample_count, \
             iterations, times_ns, median_ns, mean_ns, mean_lower_ns, mean_upper_ns, std_dev_ns, frame_count, p50_ms, \
             p95_ms, p99_ms, max_ms, over_budget, markdown, markdown_work, markdown_work_zero) \
             SELECT ?1, ?2, case_id, executable_sha256, suite, criterion_id, sample_count, iterations, times_ns, \
             median_ns, mean_ns, mean_lower_ns, mean_upper_ns, std_dev_ns, frame_count, p50_ms, p95_ms, p99_ms, \
             max_ms, over_budget, markdown, markdown_work, markdown_work_zero \
             FROM frame_result WHERE run_id = ?3 AND launch = ?4";

/// Copies one attempt of `from` (its launches, their results and its
/// block row) into `run`, numbering the launches from `next`; rows keep
/// where they were first measured. Inside the caller's transaction.
pub(crate) fn copy(
    store: &Store,
    run: &str,
    from: &str,
    key: (i64, i64, i64),
    next: &mut i64,
) -> Result<()> {
    let (block, round, attempt) = key;
    let launches = store.rows(
        "SELECT ordinal FROM frame_launch WHERE run_id = ?1 AND block = ?2 AND round = ?3 AND attempt = ?4 ORDER BY ordinal",
        vec![Sql::Text(from.into()), Sql::Integer(block), Sql::Integer(round), Sql::Integer(attempt)],
    )?;
    for row in launches {
        let old = row[0].clone();
        let new = Sql::Integer(*next);
        *next += 1;
        for sql in [COPY_LAUNCH, COPY_RESULTS] {
            let values = vec![
                Sql::Text(run.into()),
                new.clone(),
                Sql::Text(from.into()),
                old.clone(),
            ];
            store.execute(sql, values)?;
        }
    }
    store.execute(
        "INSERT INTO ab_block(run_id, block, round, attempt, suite, cases, schedule, control_status, control, \
         conditions, boot_id, used, carried_from) \
         SELECT ?1, block, round, attempt, suite, cases, schedule, control_status, control, conditions, boot_id, \
         used, COALESCE(carried_from, ?2) FROM ab_block WHERE run_id = ?2 AND block = ?3 AND round = ?4 AND attempt = ?5",
        vec![
            Sql::Text(run.into()),
            Sql::Text(from.into()),
            Sql::Integer(block),
            Sql::Integer(round),
            Sql::Integer(attempt),
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{refusal, Identity};
    use serde_json::json;

    #[test]
    fn a_changed_executable_window_or_machine_carries_nothing() {
        let sides = json!({"base": {"executables": {"editor_frames": "aa"}}, "candidate": {"executables": {"editor_frames": "bb"}}});
        let windows = json!({"mode": "given", "warm_up_seconds": 1.0, "measurement_seconds": 2.0});
        let now = Identity {
            sides: &sides,
            windows: &windows,
            machine: "m1",
        };
        let same = refusal(&sides.to_string(), &windows.to_string(), "m1", &now);
        assert_eq!(same, None);
        let mut other = sides.clone();
        other["candidate"]["executables"]["editor_frames"] = json!("cc");
        assert!(
            refusal(&other.to_string(), &windows.to_string(), "m1", &now)
                .unwrap()
                .contains("candidate executables")
        );
        assert!(refusal(
            &sides.to_string(),
            &json!({"mode": "suite"}).to_string(),
            "m1",
            &now
        )
        .unwrap()
        .contains("windows"));
        assert!(
            refusal(&sides.to_string(), &windows.to_string(), "m2", &now)
                .unwrap()
                .contains("machine")
        );
    }
}
