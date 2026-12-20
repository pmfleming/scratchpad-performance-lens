//! A finished run's seal: one SHA-256 over every row it owns, taken when it
//! finishes and checked again by `splens db check`.
//!
//! Triggers already refuse changes to a finished run; the seal catches a
//! change made around them (a trigger dropped, the file edited by another
//! tool). NULL columns are left out, so a nullable column added by a later
//! schema step leaves earlier seals valid.
use super::Store;
use anyhow::Result;
use sha2::{Digest, Sha256};
use turso::Value;

/// Every table holding a run's rows, with the order its rows are hashed in.
pub(super) const RUN_TABLES: &[(&str, &str)] = &[
    ("run_item", "case_id"),
    ("producer_run", "ordinal"),
    ("run_phase", "ordinal"),
    ("condition", "scope, subject, boundary"),
    ("executable_build", "sha256"),
    ("launch", "ordinal"),
    ("event", "launch, ordinal"),
    ("case_result", "artifact, case_id"),
    ("summary", "artifact, case_id, metric"),
    ("sample", "artifact, case_id, ordinal"),
    ("gate_outcome", "kind, gate_id"),
    ("promise_outcome", "promise_id"),
    ("artifact", "name"),
];

/// Tables a later schema step added: hashed only when the run has rows in
/// them, so the seals of runs written before the step stay valid.
pub(super) const LATER_RUN_TABLES: &[(&str, &str)] = &[
    ("frame_run", "run_id"),
    ("frame_item", "case_id"),
    ("frame_launch", "ordinal"),
    ("frame_result", "launch, case_id"),
    ("ab_block", "block, round, attempt"),
    ("ab_verdict", "case_id"),
    ("fast_run", "run_id"),
    ("fast_observation", "ordinal"),
    ("fast_decision", "coordinate"),
    ("factor_failure", "ordinal"),
];

/// The seal of `run_id`'s rows as they are now.
pub(super) fn compute(store: &Store, run_id: &str) -> Result<String> {
    let mut hasher = Sha256::new();
    let later = LATER_RUN_TABLES
        .iter()
        .filter(|(table, _)| store.has_table(table));
    for (index, (table, order)) in RUN_TABLES.iter().chain(later).enumerate() {
        let (names, rows) = store.named_rows(
            &format!("SELECT * FROM {table} WHERE run_id = ?1 ORDER BY {order}"),
            vec![Value::Text(run_id.into())],
        )?;
        if index >= RUN_TABLES.len() && rows.is_empty() {
            continue;
        }
        hasher.update(table.as_bytes());
        hasher.update([0x1e]);
        for row in rows {
            for (name, value) in names.iter().zip(&row) {
                fold(&mut hasher, name, value);
            }
            hasher.update([0x1e]);
        }
    }
    Ok(super::sha256_hex(&hasher.finalize()))
}

fn fold(hasher: &mut Sha256, name: &str, value: &Value) {
    let (tag, bytes): (u8, Vec<u8>) = match value {
        Value::Null => return,
        Value::Integer(number) => (1, number.to_le_bytes().to_vec()),
        Value::Real(number) => (2, number.to_le_bytes().to_vec()),
        Value::Text(text) => (3, text.as_bytes().to_vec()),
        Value::Blob(bytes) => (4, bytes.clone()),
    };
    hasher.update(name.as_bytes());
    hasher.update([0x1f, tag]);
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(&bytes);
}
