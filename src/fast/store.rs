//! A fast run's rows (schema step 5): what it is, every observation it took
//! and the word each coordinate ended with, all written while the run is
//! `running` and sealed with it.
use crate::artifacts::fast_screen::FastRow;
use crate::store::rows::{insert, Conflict};
use crate::store::Store;
use anyhow::Result;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct FastRunRow {
    pub(crate) run_id: String,
    pub(crate) tool: String,
    pub(crate) selected: i64,
    pub(crate) floors: BTreeMap<String, f64>,
    pub(crate) seed: Option<i64>,
    pub(crate) screen_only: bool,
}

/// One observation as the store keeps it.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct ObservationRow {
    pub(crate) run_id: String,
    pub(crate) ordinal: i64,
    pub(crate) pass: i64,
    pub(crate) attempt: i64,
    pub(crate) coordinate: String,
    pub(crate) case_id: String,
    pub(crate) protocol: String,
    pub(crate) value: Option<f64>,
    pub(crate) category: Option<String>,
    pub(crate) failure: Option<serde_json::Value>,
    pub(crate) mark: String,
    pub(crate) scored: bool,
    pub(crate) detail: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct DecisionRow<'a> {
    run_id: &'a str,
    coordinate: &'a str,
    case_id: &'a str,
    reference_id: Option<&'a str>,
    lower: Option<f64>,
    upper: Option<f64>,
    reason: &'a str,
    word: &'a str,
    side: Option<&'a str>,
    observations: String,
    child_run_id: Option<&'a str>,
    child_value: Option<f64>,
    child_verdict: Option<&'a str>,
    agrees: Option<bool>,
}

/// The fast run's own row; in the caller's transaction or its own.
pub(crate) fn begin(store: &Store, row: &FastRunRow) -> Result<()> {
    insert(store, "fast_run", row, Conflict::Fail).map(drop)
}

/// Every observation and decision of the run; in the caller's transaction.
pub(crate) fn finish(
    store: &Store,
    observations: &[ObservationRow],
    rows: &[FastRow],
    run_id: &str,
) -> Result<()> {
    for observation in observations {
        insert(store, "fast_observation", observation, Conflict::Fail)?;
    }
    for row in rows {
        insert(
            store,
            "fast_decision",
            &decision(run_id, row),
            Conflict::Fail,
        )?;
    }
    Ok(())
}

fn decision<'a>(run_id: &'a str, row: &'a FastRow) -> DecisionRow<'a> {
    let reference = row.reference.as_ref();
    let child = row.child.as_ref();
    DecisionRow {
        run_id,
        coordinate: &row.coordinate,
        case_id: &row.case_id,
        // An A/B pair's centre is not stored: it has no id.
        reference_id: reference
            .map(|r| r.reference_id.as_str())
            .filter(|id| !id.is_empty()),
        lower: reference.and_then(|r| r.lower),
        upper: reference.and_then(|r| r.upper),
        reason: &row.reason,
        word: &row.word,
        side: row.side.as_deref(),
        observations: serde_json::json!(row.observations).to_string(),
        child_run_id: child.map(|c| c.run_id.as_str()),
        child_value: child.and_then(|c| c.value),
        child_verdict: child.map(|c| c.verdict.as_str()),
        agrees: child.and_then(|c| match c.verdict.as_str() {
            "confirms" => Some(true),
            "clears" => Some(false),
            _ => None,
        }),
    }
}

/// The newest full check `run_id` started (its `parent_run_id`).
pub(crate) fn child_run(store: &Store, run_id: &str) -> Option<String> {
    store
        .texts(
            "SELECT run_id FROM run WHERE parent_run_id = ?1 ORDER BY started_at DESC LIMIT 1",
            vec![turso::Value::Text(run_id.into())],
        )
        .ok()?
        .into_iter()
        .next()
}
